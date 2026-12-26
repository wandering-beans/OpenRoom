"""Original 120 BPM stereo score, edit cues, and English voice mix."""

from pathlib import Path

import numpy as np
import soundfile as sf
from scipy import signal

OUT = Path("dist/openroom-film")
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
            put(music, s, x * env, 0.010 if i else 0.016, 0.76 * side)


def impact(s, level):
    t = time(1.9)
    x = np.sin(tau * (44 * t + 1.6 * (1 - np.exp(-45 * t)))) * np.exp(-3.7 * t)
    x += 0.26 * noise(t, 70, 280) * np.exp(-5 * t) + 0.10 * noise(
        t, 1400, 7800
    ) * np.exp(-23 * t)
    put(fx, s, x, level)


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
        put(fx, s + dt, x, amp, 0.25 if dt else -0.25)


# Four movements, each built around a different voicing of the opening motif.
chords = [
    (38, 53, 57, 60, 64),
    (34, 53, 57, 60, 62),
    (41, 53, 57, 60, 67),
    (36, 52, 55, 62, 64),
    (31, 50, 53, 57, 62),
    (33, 52, 55, 60, 64),
    (34, 50, 53, 57, 65),
    (36, 52, 55, 60, 67),
]
for bar in range(75):
    s = 4 * bar
    seq = (
        [0, 1, 2, 3, 4, 6, 0, 3]
        if s < 100
        else [4, 0, 5, 6, 4, 5, 0, 3]
        if s < 208
        else [2, 3, 0, 1, 2, 5, 6, 3]
    )
    notes = (
        chords[seq[bar % 8]]
        if s < 284
        else [
            (34, 53, 57, 60, 65),
            (36, 52, 55, 60, 64),
            (41, 53, 57, 60, 67),
            (41, 53, 57, 60, 65),
        ][bar - 71]
    )
    if bar not in (0, 24, 25, 42, 52, 70):
        swell(s, notes, 3.93)
    if s in (96, 100, 168, 208, 280, 288, 296):
        continue
    for j in range(16):
        at = s + j * 0.25
        pulse = 14 < at < 96 or 136 < at < 168 or 210 < at < 282
        if pulse and j in (0, 3, 6, 8, 12, 14):
            t = time(0.49)
            a = tau * note(notes[0] + (12 if j in (3, 14) else 0)) * t
            put(
                music,
                at,
                np.tanh(np.sin(a) + 0.38 * np.sin(2 * a))
                * np.exp(-9 * t)
                * (1 - np.exp(-95 * t)),
                0.052 if j % 4 == 0 else 0.025,
                0,
            )
        if pulse and j % 4 == 2:
            t = time(0.115)
            put(fx, at, noise(t, 4300, 8800) * np.exp(-40 * t), 0.013, 0.3)
        if pulse and j in (4, 12):
            t = time(0.12)
            put(fx, at, noise(t, 510, 3800) * np.exp(-26 * t), 0.019, -0.18)
        if pulse and j % 4 == 0:
            t = time(0.35)
            put(
                music,
                at,
                np.sin(tau * (54 * t + 1.24 * (1 - np.exp(-46 * t)))) * np.exp(-12 * t),
                0.047,
                0,
            )
    for j, k in enumerate([2, 4, 3, 1] if bar % 2 else [4, 3, 2, 3]):
        if j == 1 and bar % 3 == 0 or s > 284 and j > 1:
            continue
        if not pulse and j % 2:
            continue
        key(
            s + [0, 0.75, 1.5, 3.25][j],
            notes[k] + (12 if bar % 4 == 2 else 0),
            0.033 if j == 0 else 0.021,
            0.32 * (-1) ** j,
        )
for i in range(40):
    start = i * 7.45
    t = time(6.75)
    env = np.sin(np.pi * t / 6.75) ** 1.7
    for side in (-1, 1):
        put(
            fx,
            start,
            env * (noise(t, 105, 740) + 0.32 * noise(t, 940, 6200)),
            0.019 if i in (0, 5, 13, 24, 37, 38) else 0.010,
            side * 0.84,
        )
for s in (
    4.7,
    15.7,
    23.5,
    46,
    55.4,
    65,
    89,
    99.5,
    109,
    139.5,
    172,
    193,
    212,
    225,
    233.5,
    247,
    267,
    278,
    285,
    292,
):
    sweep(s - 0.57, 0.74, 0.023)
    impact(s, 0.10)
for s in (
    5,
    9.6,
    16,
    32,
    39.5,
    46,
    60,
    69,
    74,
    82,
    89,
    106.5,
    112.5,
    122.6,
    128.6,
    140,
    145,
    151,
    156,
    162,
    166,
    173,
    181,
    194,
    205,
    213,
    214,
    215,
    216,
    217,
    218,
    219,
    225,
    234,
    246,
    257,
    267,
    268,
    269,
    277,
    279,
    281,
    283,
):
    shutter(s, 0.042)
rows = Path(__file__).with_name("dialogue.tsv").read_text().splitlines()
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
    a = np.tanh(0.21 * a / a.std())
    j = round(start * S)
    vo[j : j + len(a)] = a * 0.129 / a.std()
    dur = len(a) / S
    nextt = float(rows[i + 1].split("\t")[0]) if i + 1 < len(rows) else 300.1
    end = min(nextt - 0.16, start + max(dur + 0.86, len(jp) * 0.136, 2.45))
    if i == len(rows) - 1:
        end = 300
    assert start + dur < nextt
    for a0, b0 in [(j - round(S * 0.38), j + len(a) + round(0.63 * S))]:
        ts = np.arange(b0 - a0) / S
        vol[a0:b0] = np.minimum(
            vol[a0:b0], np.interp(ts, [0, 0.34, 0.38 + dur, ts[-1]], [1, 0.44, 0.44, 1])
        )
    srt.append(f"{i + 1}\n{stamp(start - 0.08)} --> {stamp(end)}\n{jp}\n")
(OUT / "OpenRoom-5min.ja.srt").write_text("\n".join(srt))
mix = music * vol[:, None] + fx + vo[:, None]
mix = mix[: 300 * S]
mix[:S] *= np.linspace(0, 1, S)[:, None]
mix[-3 * S :] *= np.linspace(1, 0, 3 * S)[:, None]
sf.write(OUT / "mix.wav", 0.89 * np.tanh(mix * 1.44), S, subtype="PCM_24")
