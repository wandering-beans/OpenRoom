"""Original 120 BPM stereo score, edit cues, and English voice mix."""

import subprocess
from pathlib import Path

import numpy as np
import soundfile as sf
from scipy import signal

OUT = Path("dist/openroom-launch")
S = 48000
rng = np.random.default_rng(312)
music = np.zeros((302 * S, 2), dtype="f")
fx = np.zeros_like(music)
vo = np.zeros(len(music))
tau = 2 * np.pi


def time(seconds):
    return np.arange(round(seconds * S)) / S


def put(track, start, x, gain, pan=0):
    i = round(start * S)
    y = track[i : i + len(x)]
    y += x[: len(y), None] * gain * np.sqrt([1 - pan, 1 + pan])


def noise(t, lo, hi):
    f = signal.butter(2, [lo, hi], "bandpass", fs=S, output="sos")
    x = signal.sosfilt(f, rng.standard_normal(t.size))
    return x / x.std()


def note(n):
    return 440 * 2 ** ((n - 69) / 12)


def key(s, n, amp, pan):
    t = time(2.8)
    p = tau * note(n) * t
    a = (
        np.sin(p)
        + 0.48 * np.sin(2.002 * p) * np.exp(-t * 3)
        + 0.19 * np.sin(3.013 * p) * np.exp(-t * 7)
    )
    a *= (1 - np.exp(-t * 190)) * np.exp(-t * 2.4)
    put(music, s, a, amp, pan)
    put(music, s + 0.375, a, amp * 0.23, -pan)


def swell(s, notes, duration):
    t = time(duration + 1.3)
    env = np.interp(t, [0, 0.48, duration - 0.08, duration + 1.3], [0, 1, 0.86, 0])
    for i, n in enumerate(notes):
        for side in [-1, 1]:
            phase = tau * (
                note(n) * (1 + side * 0.0018) * t + 0.032 * np.sin(3 * t + i * 2)
            )
            x = (
                np.sin(phase)
                + 0.29 * np.sin(phase * 2)
                + 0.14 * np.sin(phase * 3)
                + 0.07 * np.sin(phase * 5)
            )
            put(music, s, x * env, 0.006 if i else 0.009, 0.76 * side)


def impact(s, level):
    t = time(1.9)
    x = np.sin(tau * (44 * t + 1.6 * (1 - np.exp(-45 * t)))) * np.exp(-3.7 * t)
    x += 0.26 * noise(t, 70, 280) * np.exp(-5 * t) + 0.10 * noise(
        t, 1400, 7800
    ) * np.exp(-23 * t)
    put(fx, s, x * (1 - np.exp(-t * 1100)), level)


def sweep(s, d, gain):
    t = time(d)
    for side in [-1, 1]:
        env = np.sin(np.pi * (t / d) ** 1.8) ** 3
        put(
            fx,
            s,
            (noise(t, 125, 850) + 0.27 * noise(t, 900, 4900)) * env,
            gain,
            0.76 * side,
        )


def shutter(s, amp):
    for dt, f in [(0, 1640), (0.025, 810), (0.073, 1120)]:
        t = time(0.115)
        x = (noise(t, 430, 11000) + 0.75 * np.sin(t * tau * f)) * np.exp(-98 * t)
        put(fx, s + dt, x * (1 - np.exp(-t * 3000)), amp, 0.25 if dt else -0.25)


# 120 BPM. Each two-second bar has four beats.
chords = [
    (38, 53, 57, 60, 64, 69),
    (34, 53, 57, 62, 65, 69),
    (41, 53, 57, 60, 64, 67),
    (36, 52, 55, 60, 62, 67),
    (31, 50, 53, 57, 62, 65),
    (33, 52, 55, 60, 64, 69),
    (34, 50, 53, 57, 60, 65),
    (36, 52, 55, 60, 64, 67),
]
for bar in range(150):
    s = 2 * bar
    idx = (
        [0, 1, 2, 3, 4, 6, 0, 7]
        if s < 120
        else [4, 0, 5, 1, 4, 5, 0, 7]
        if s < 208
        else [2, 3, 0, 1, 4, 6, 0, 3]
    )[(bar // 2) % 8]
    if s >= 284:
        idx = [1, 3, 2, 2][(s - 284) // 4]
    chord = chords[idx]
    if s % 4 == 0 and s not in [16, 116, 144, 160, 208, 280]:
        swell(s, chord, 3.9)
    if s in [14, 16, 38, 58, 118, 144, 160, 208, 254, 280, 290, 298]:
        continue
    punch = s < 14 or 20 <= s < 116 or 174 <= s < 198 or 210 <= s < 280
    run = s < 14 or 40 <= s < 74 or 92 <= s < 116 or 210 <= s < 234 or 248 <= s < 280
    for j in range(8):
        at = s + j * 0.25
        if punch and (j % 2 == 0 and (run or j in (0, 6))):
            t = time(0.42)
            hit = np.sin(tau * (50 * t + 1.6 * (1 - np.exp(-42 * t)))) * np.exp(-12 * t)
            put(music, at, hit * (1 - np.exp(-t * 900)), 0.135 if run else 0.1, 0)
        if punch and j in (2, 6):
            t = time(0.23)
            snare = noise(t, 520, 6200) * 0.49 + np.sin(tau * 194 * t) * np.exp(-t * 18)
            put(music, at, snare * np.exp(-t * 22) * (1 - np.exp(-t * 700)), 0.043, 0)
        if punch and j % 2:
            t = time(0.12)
            put(
                music,
                at,
                noise(t, 5200, 12500) * np.exp(-t * 47) * (1 - np.exp(-t * 1900)),
                0.014,
                (-1) ** (j // 2) * 0.55,
            )
        if j in ([0, 3, 5, 6] if run else [0, 5] if punch else [0]):
            t = time(0.6)
            phase = tau * note(chord[0] + (12 if j == 3 else 0)) * t
            put(
                music,
                at,
                (np.sin(phase) + 0.26 * np.sin(phase * 2) + 0.1 * np.sin(phase * 3))
                * np.exp(-6 * t)
                * (1 - np.exp(-t * 46)),
                0.075,
                0,
            )
        if j in ([0, 1, 3, 4, 6, 7] if run else [0, 3, 6] if punch else [0, 5]):
            n = chord[
                ([1, 3, 2, 5, 4, 2, 3, 4] if bar % 2 else [3, 4, 5, 2, 1, 2, 4, 3])[j]
            ]
            key(
                at,
                n + 12 * (bar % 4 == 3 and j > 3),
                0.031 if j == 0 else 0.020,
                (-1) ** (bar + j) * 0.46,
            )
for beat in [
    1.5,
    3,
    5,
    8,
    12,
    14,
    20,
    28,
    36,
    40,
    45,
    52,
    62,
    70,
    82,
    92,
    106,
    116,
    120,
    125,
    135,
    146,
    162,
    174,
    186,
    198,
    210,
    217,
    224,
    230,
    241,
    255,
    266,
    276,
    280,
    287,
    292,
]:
    sweep(beat - 0.65, 0.76, 0.019)
    impact(beat, 0.092)
for at in [
    3,
    4,
    5.5,
    6,
    6.5,
    7,
    8,
    10,
    11,
    24,
    26,
    28,
    32,
    54,
    66,
    70,
    74,
    86,
    92,
    96,
    102,
    106,
    141,
    152,
    168,
    181,
    192,
    202,
    214,
    217,
    218,
    219,
    220,
    221,
    222,
    223,
    226,
    236,
    241,
    248,
    258,
    260,
    261,
    262,
    268,
    272,
    276,
    278,
    280,
    283,
    285,
]:
    shutter(at, 0.032)
for s in [74, 174, 227, 281]:
    t = time(7.8)
    for side in (-1, 1):
        put(
            fx,
            s,
            np.sin(t * np.pi / 7.8) ** 2 * noise(t, 100, 1800),
            0.012,
            side * 0.75,
        )
rows = Path(__file__).with_name("script.tsv").read_text().splitlines()
srt = []
vol = np.ones(len(vo), dtype="f")


def stamp(t):
    ms = round(t * 1000)
    return f"00:{ms // 60000:02d}:{ms // 1000 % 60:02d},{ms % 1000:03d}"


for i, row in enumerate(rows):
    start, en, jp = row.split("\t")
    start = float(start)
    a, sr = sf.read(OUT / "voice" / f"{i:02}.wav")
    a = signal.resample_poly(a, S, sr)
    a = signal.sosfilt(signal.butter(2, 72, fs=S, btype="highpass", output="sos"), a)
    # Set phrase gain from active speech, then smooth the envelope over 80 ms.
    # No waveshaping or saturation on speech or the stereo bus.
    rms = np.sqrt(
        np.maximum(0, signal.fftconvolve(a * a, np.ones(3840) / 3840, mode="same"))
    )
    ref = np.percentile(rms, 80)
    a *= (0.161 / ref) * np.maximum(rms / ref, 0.7) ** (-0.43)
    n = round(0.008 * S)
    a[:n] *= np.linspace(0, 1, n)
    a[-n:] *= np.linspace(1, 0, n)
    j = round(start * S)
    vo[j : j + len(a)] = a
    dur = len(a) / S
    nextt = float(rows[i + 1].split("\t")[0]) if i + 1 < len(rows) else 300.1
    end = min(nextt - 0.16, start + max(dur + 0.86, len(jp) * 0.136, 2.45))
    if i == len(rows) - 1:
        end = 300
    assert start + dur < nextt
    for a0, b0 in [(j - round(S * 0.38), j + len(a) + round(0.63 * S))]:
        ts = np.arange(b0 - a0) / S
        vol[a0:b0] = np.minimum(
            vol[a0:b0], np.interp(ts, [0, 0.34, 0.38 + dur, ts[-1]], [1, 0.40, 0.40, 1])
        )
    srt.append(f"{i + 1}\n{stamp(start - 0.08)} --> {stamp(end)}\n{jp}\n")
(OUT / "OpenRoom-Launch.ja.srt").write_text("\n".join(srt))
mix = music * 1.20 * vol[:, None] + fx * vol[:, None] + vo[:, None]
mix = mix[: 300 * S]
mix[:S] *= np.linspace(0, 1, S)[:, None]
mix[-3 * S :] *= np.linspace(1, 0, 3 * S)[:, None]
# Feed floating point samples directly into a four-times oversampled limiter.
subprocess.run(
    [
        "ffmpeg",
        "-v",
        "error",
        "-y",
        "-f",
        "f32le",
        "-ar",
        str(S),
        "-ac",
        "2",
        "-i",
        "pipe:0",
        "-af",
        "volume=1dB,aresample=192000,alimiter=limit=0.68:attack=12:release=120:level=false:latency=1,aresample=48000",
        "-c:a",
        "aac",
        "-b:a",
        "320k",
        str(OUT / "sound.m4a"),
    ],
    input=mix.astype("<f4").tobytes(),
    check=True,
)
