"""Original 120 BPM stereo score, edit cues, and English voice mix."""

from pathlib import Path

import numpy as np
import soundfile as sf
from scipy import signal

OUT = Path("dist/openroom-pv")
S = 48000
rng = np.random.default_rng(312)
music = np.zeros((60 * S, 2))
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
            phase = tau * (note(n) * (1 + side * 0.0018) * t + 0.032 * np.sin(3 * t + i * 2))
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
    x += 0.26 * noise(t, 70, 280) * np.exp(-5 * t) + 0.10 * noise(t, 1400, 7800) * np.exp(-23 * t)
    put(fx, s, x, level)


def sweep(s, d, gain):
    t = time(d)
    for side in [-1, 1]:
        env = np.sin(np.pi * (t / d) ** 1.8) ** 3
        put(fx, s, (noise(t, 125, 850) + 0.27 * noise(t, 900, 4900)) * env, gain, 0.76 * side)


def shutter(s, amp):
    for dt, f in [(0, 1640), (0.025, 810), (0.073, 1120)]:
        t = time(0.115)
        x = (noise(t, 430, 11000) + 0.75 * np.sin(t * tau * f)) * np.exp(-98 * t)
        put(fx, s + dt, x, amp, 0.25 if dt else -0.25)


# Minor ninths open into a sustained major chord on the logo.
chords = [(38, 53, 57, 60, 64), (34, 53, 57, 60, 62), (41, 53, 57, 60, 67), (36, 52, 55, 62, 64)]
for bar in range(15):
    s = bar * 4
    notes = chords[bar % 4] if bar < 14 else (41, 53, 57, 60, 65)
    swell(s, notes, 4)
    for j in range(16):
        b = s + j * 0.25
        if b >= 55.75 or b < 4 or 39.8 < b < 42:
            continue
        root = notes[0]
        if j % 4 in (0, 3) or 30 <= b < 39 or 45 <= b < 55:
            t = time(0.33)
            p = tau * note(root + (12 if j % 4 == 3 else 0)) * t
            x = np.tanh(1.3 * np.sin(p) + 0.46 * np.sin(2 * p) + 0.23 * np.sin(3 * p))
            put(music, b, x * (1 - np.exp(-65 * t)) * np.exp(-10 * t), 0.075 if j % 2 == 0 else 0.044)
        if j % 2 == 0 and (j % 4 == 0 or b > 8):
            t = time(0.48)
            put(
                music, b, np.sin(tau * (48 * t + 1.36 * (1 - np.exp(-58 * t)))) * np.exp(-12 * t), 0.125
            )
        if j % 8 == 4 and b >= 8:
            t = time(0.32)
            x = noise(t, 1100, 9400) * np.exp(-23 * t) + 0.62 * np.sin(tau * 176 * t) * np.exp(-26 * t)
            put(music, b, x, 0.038)
        if b > 8 and (j % 2 == 1 or 44 <= b < 55):
            t = time(0.14)
            put(
                music,
                b,
                noise(t, 6900, 15500) * np.exp(-49 * t),
                0.015 if j % 2 else 0.008,
                0.36 * (-1) ** (j // 2),
            )
        if j in (0, 3, 6, 10, 12, 15) and b > 7:
            k = (0, 3, 6, 10, 12, 15).index(j)
            key(
                b,
                notes[[2, 3, 4, 3, 1, 2][k]] + (12 if bar in (3, 6, 8, 11, 12, 13) else 0),
                0.025,
                (-1) ** k * 0.45,
            )
for s, n in [
    (0, 69),
    (4, 74),
    (6, 72),
    (14, 67),
    (20, 65),
    (31, 74),
    (39, 69),
    (41, 77),
    (42, 76),
    (43, 72),
    (44, 69),
    (50, 72),
    (54, 76),
    (56, 65),
    (56.14, 72),
    (56.33, 77),
]:
    key(s, n, 0.052, 0)
for s in [0, 4, 9, 14, 20, 26, 31, 34.5, 37, 41, 45, 50, 53.5, 56]:
    impact(s, 0.17 if s in [0, 4, 31, 41, 56] else 0.115)
    if s:
        sweep(s - 0.66, 0.82, 0.025)
for s in (1.67, 1.9, 2.12, 2.35, 2.57, 2.8, 3.04, 3.32):
    shutter(s, 0.079)
for s in [
    10.33,
    10.58,
    10.83,
    11.08,
    11.33,
    12,
    16,
    21.33,
    23.15,
    27.5,
    33.2,
    34.5,
    35.3,
    36,
    38.38,
    46.5,
    48,
    51.1,
    51.8,
    52.6,
]:
    shutter(s, 0.041)
for s, d in [(0, 4), (16.6, 3.4), (23.8, 2.4), (40, 5.1), (52.8, 5.8)]:
    t = time(d)
    for side in [-1, 1]:
        surf = noise(t, 90, 610) + 0.35 * noise(t, 600, 4500)
        put(fx, s, surf * np.sin(np.pi * t / d) ** 1.35, 0.016, side * 0.85)

# Gaps between sentences leave space for mechanical and transition sounds.
starts = {
    0: 0.50,
    4: 4.04,
    9: 9.57,
    14: 14.5,
    20: 20.60,
    26: 26.82,
    31: 31.42,
    37: 37.45,
    45: 45.60,
    50: 50.20,
    56: 56.56,
}
for n, at in starts.items():
    voice, sr = sf.read(OUT / "voice" / f"{n:02}.wav")
    voice = signal.resample_poly(voice, S, sr)
    voice = signal.sosfilt(signal.butter(2, 74, fs=S, btype="highpass", output="sos"), voice)
    voice = np.tanh(voice * 0.19 / np.std(voice))
    voice *= 0.129 / np.std(voice)
    start = round(at * S)
    assert start + len(voice) < len(vo) and not np.any(vo[start : start + len(voice)])
    vo[start : start + len(voice)] = voice
t = time(60)
env = signal.fftconvolve(abs(vo), np.hanning(24000) / 12000, mode="same")
mix = music * (1.21 - 0.55 * np.clip(env[:, None] * 12, 0, 1)) + fx + vo[:, None]
mix *= np.interp(t, [0, 0.008, 57.9, 59.93], [0, 1, 1, 0])[:, None]
sf.write(OUT / "mix.wav", 0.91 * np.tanh(mix * 1.36), S, subtype="PCM_24")
