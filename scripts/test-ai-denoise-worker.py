#!/usr/bin/env python3
"""Exercise the RAW denoiser, including legacy worker arguments, without any model files."""
import argparse
from importlib import import_module
import json
import os
from pathlib import Path
import random
import struct
import tempfile

worker = import_module('test-develop-worker')
resident = import_module('test-preview-equivalence')
raw_engine = import_module('test-raw-engine')
neutral_dng = import_module('test-highlight-recovery').neutral_dng


def check_crop(path, origin, size):
    tags = worker.tiff_tags(path)
    for tag, expected in ((50719, origin), (50720, size)):
        kind, count, value = tags[tag]
        assert (kind, count) == (3, 2)
        actual = (value & 0xffff, value >> 16)
        assert actual == expected, (path, tag, actual, expected)


def check_previews(process, raw, trial, recipe):
    original, _ = resident.render(process, raw, 0, recipe)
    size = (original['width'], original['height'])
    for name in ('before.png', 'after.png'):
        actual = struct.unpack('>II', (trial / name).read_bytes()[16:24])
        assert actual == size, (raw, name, actual, size)


def explicit_crop(binary, root, process):
    # DefaultCropOrigin is relative to the active samples, before EXIF rotation.
    raw = root / 'offset.dng'
    neutral_dng(raw, orientation=6)
    tags = worker.tiff_tags(raw)
    data = raw.read_bytes()
    start = tags[273][2]
    header = bytearray(data[:start])
    offset = raw_engine.add_dng_ifd(header, tags, [data[start:]], {
        50829: [8, 16, 120, 240], 50719: [13, 5], 50720: [200, 96]})
    struct.pack_into('<I', header, 4, offset)
    raw.write_bytes(header)
    trial = root / 'offset'
    trial.mkdir()
    recipe = dict(version=1, crop=[.1, .15, .8, .7])
    (trial / 'settings.json').write_text(json.dumps(recipe))
    worker.run(binary, '--ai-denoise-session', raw, trial, 'analytic', 0)
    check_crop(trial / 'result.dng', (13, 5), (200, 96))
    check_previews(process, raw, trial, recipe)


def analytic_trials(binary, root, process):
    # Different sensor responses expose any incorrect phase assignment or color mixing.
    # The shifted X-Trans cell has no blue or red in one 2x2 corner.
    xtrans = 'GGRGGBGGBGGRBRGRBGGGBGGRGGRGGBRBGBRG'
    for pattern in ('RGGB', 'GRBG', 'GBRG', 'BGGR', xtrans):
        raw = root / f'{pattern}.dng'
        cfa = ['RGB'.index(color) for color in pattern]
        period = 6 if pattern == xtrans else 2
        width, height = 288, 216
        neutral_dng(raw, cfa=cfa, width=width, height=height)
        rng = random.Random(42)
        levels = (400, 970, 630)
        samples = [round(rng.gauss(levels[cfa[period * (y % period) + x % period]], 28))
                   for y in range(height) for x in range(width)]
        with raw.open('r+b') as stream:
            stream.seek(-2 * len(samples), 2)
            stream.write(struct.pack(f'<{len(samples)}H', *samples))
        original = worker.digest(raw)
        trial = root / pattern
        trial.mkdir()
        # Film grain is seeded from file contents. A disposable uncompressed
        # DNG must give the same grain as the saved lossless DNG.
        recipe = dict(version=1, noise_luma=0, noise_color=0)
        if pattern == xtrans:
            recipe.update(film_look='tri-x-400-v3', film_grain=100)
        elif pattern == 'RGGB':
            recipe.update(quarter_turns=1, flip_h=True, crop=[.12, .12, .7, .7],
                          exposure=.5, contrast=20, angle=1.2, raw_temperature=4850, raw_tint=8,
                          masks=[dict(name='Edge', enabled=True, invert=False, amount=1,
                                      adjustments=dict(exposure=.4),
                                      shapes=[dict(kind='linear', operation='add', start=[.2, .25],
                                                   end=[.8, .7], radius=.1, feather=.5, opacity=1,
                                                   points=[], color=[.5, .5, .5], range=[.1, .8])])])
        settings = json.dumps(recipe)
        (trial / 'settings.json').write_text(settings)
        metrics = worker.run(binary, '--ai-denoise-session', raw, trial, 'analytic', 100)
        assert metrics['provider'] == 'analytic' and metrics['tiles'] == 0, metrics
        expected = {'before.png', 'before.json', 'after.png', 'result.dng', 'settings.json', 'analytic.u16'}
        assert {f.name for f in trial.iterdir()} == expected
        rgb = (trial / 'analytic.u16').read_bytes()
        assert len(rgb) == 6 * len(samples)
        for channel, level in enumerate(levels):
            errors = [pixel[channel] * 4095 / 65535 - level for pixel in struct.iter_unpack('=HHH', rgb)]
            assert sum(e * e for e in errors) / len(errors) < 25, (pattern, channel)
            assert max(map(abs, errors)) < level * 0.5, (pattern, channel)
        assert worker.digest(trial / 'after.png') != worker.digest(trial / 'before.png')
        base = worker.run(binary, '--develop-base', trial / 'result.dng', root / f'{pattern}.tif', 0)
        margin = 7 if pattern == xtrans else 4
        size = (width - 2 * margin, height - 2 * margin)
        check_crop(trial / 'result.dng', (margin, margin), size)
        assert (base['width'], base['height']) == size, base
        check_previews(process, raw, trial, recipe)
        if pattern in ('RGGB', xtrans):
            # A reused session, a new session and reopening the compressed
            # output directly must all show and save the same pixels.
            results = []
            for mode in ('cached', 'fresh', 'direct'):
                repeat = trial / mode
                repeat.mkdir()
                (repeat / 'settings.json').write_text(settings)
                if mode == 'cached':
                    (repeat / 'analytic.u16').write_bytes(rgb)
                    for name in ('before.png', 'before.json'):
                        (repeat / name).write_bytes((trial / name).read_bytes())
                    # A current preview must be reused even when re-rendering would look identical.
                    os.utime(repeat / 'before.png', (0, 0))
                command = '--ai-denoise' if mode == 'direct' else '--ai-denoise-session'
                metrics = worker.run(binary, command, raw, repeat, 'analytic', 50)
                assert metrics['provider'] == ('cached' if mode == 'cached' else 'analytic'), metrics
                if mode == 'cached':
                    assert (repeat / 'before.png').stat().st_mtime == 0
                files = expected - {'analytic.u16', 'before.json'} if mode == 'direct' else expected
                assert {f.name for f in repeat.iterdir()} == files
                assert worker.digest(repeat / 'before.png') == worker.digest(trial / 'before.png')
                check_crop(repeat / 'result.dng', (margin, margin), size)
                results.append((worker.digest(repeat / 'after.png'), worker.digest(repeat / 'result.dng')))
            assert len(set(results)) == 1 and results[0][0] != worker.digest(trial / 'after.png')
            # Back at zero, a reused original must match the saved, unfiltered
            # result even when the film emulation adds visible grain.
            cached = trial / 'cached'
            def rerun(strength):
                for name in ('after.png', 'result.dng'):
                    (cached / name).unlink()
                return worker.run(binary, '--ai-denoise-session', raw, cached, 'analytic', strength)
            metrics = rerun(0)
            assert metrics['provider'] == 'none', metrics
            check_crop(cached / 'result.dng', (margin, margin), size)
            original_preview = worker.digest(trial / 'before.png')
            assert worker.digest(cached / 'after.png') == original_preview
            assert {f.name for f in cached.iterdir()} == expected
            if pattern == 'RGGB':
                # Installing and removing a DCP changes only the rendered preview.
                profile = root / (base['raw']['camera'] + '.dcp')
                raw_engine.profile(profile, 1)
                rerun(0)
                updated = worker.digest(cached / 'before.png')
                assert updated == worker.digest(cached / 'after.png') and updated != original_preview
                profile.unlink()
                metrics = rerun(50)
                assert metrics['provider'] == 'cached' and worker.digest(cached / 'before.png') == original_preview
        assert worker.digest(raw) == original
    print('Mathematical model: all four Bayer patterns and X-Trans passed.', flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binary', type=Path)
    args = parser.parse_args()
    binary = args.binary.resolve()
    with tempfile.TemporaryDirectory() as temporary:
        root = Path(temporary)
        os.environ['OPENROOM_CAMERA_PROFILES'] = str(root)
        with resident.worker(binary) as process:
            explicit_crop(binary, root, process)
            analytic_trials(binary, root, process)
        # Auto WB on some CRWs has no saved multipliers. A crop must still
        # inherit the full-frame estimate, including colors outside the crop.
        source = root / 'missing-wb.dng'
        trial = root / 'estimated'
        trial.mkdir()
        samples = ((400, 970, 630 if x < 64 else 490)[x % 2 + y % 2]
                   for y in range(128) for x in range(256))
        neutral_dng(source, samples=samples, neutral=None)
        worker.run(binary, '--ai-denoise', source, trial, 'analytic', '--crop')
        with resident.worker(binary) as process:
            def neutral(file):
                return resident.request_frame(process, file, 384, {})[0]['base']['raw']['neutral']
            expected, actual = neutral(source), neutral(trial / 'result.dng')
            assert .39 < expected[0] < .44 and .53 < expected[2] < .58, expected
            assert max(abs(x-y) for x, y in zip(expected, actual)) < .00002, (expected, actual)
        raw = root / '比較.dng'
        # A noiseless ramp can legitimately be unchanged at 100%. Use noisy samples here.
        (root / "RGGB.dng").rename(raw)
        original = worker.digest(raw)
        for mode in ('auto', 'cpu', 'analytic'):
            trial = root / mode
            trial.mkdir()
            metrics = worker.run(binary, '--ai-denoise', raw, trial, mode, '--crop')
            assert metrics['provider'] == 'analytic' and metrics['tiles'] == 0, metrics
            check_crop(trial / 'result.dng', (0, 0), (216, 216))
            assert worker.digest(trial / 'result.dng') == worker.digest(root / 'auto' / 'result.dng')
        # Exercise the full, rectangular comparison. At zero strength both views coincide.
        for strength in (0, 100):
            trial = root / str(strength)
            trial.mkdir()
            (trial / 'settings.json').write_text('{"version":1}')
            worker.run(binary, '--ai-denoise', raw, trial, 'auto', str(strength))
            before, after = [trial / name for name in ('before.png', 'after.png')]
            for preview in (before, after):
                assert struct.unpack('>II', preview.read_bytes()[16:24]) == (280, 208)
            reference = worker.digest(root / '0' / 'before.png')
            assert worker.digest(before) == reference
            assert (worker.digest(after) == reference) == (strength == 0)
        assert worker.digest(raw) == original


if __name__ == '__main__':
    main()
