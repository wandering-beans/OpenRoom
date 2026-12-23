#!/usr/bin/env python3
"""Exercise the mathematical denoiser and compare automatic AI against its CPU reference."""
import argparse
from importlib import import_module
import json
from pathlib import Path
import random
import struct
import sys
import tempfile

worker = import_module('test-develop-worker')
neutral_dng = import_module('test-highlight-recovery').neutral_dng


def analytic_trials(binary, root):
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
                          exposure=.5, contrast=20, angle=1.2, raw_temperature=4850, raw_tint=8)
        settings = json.dumps(recipe)
        (trial / 'settings.json').write_text(settings)
        metrics = worker.run(binary, '--ai-denoise-session', raw, trial, 'analytic', 100)
        assert metrics['provider'] == 'analytic' and metrics['tiles'] == 0, metrics
        expected = {'before.png', 'after.png', 'result.dng', 'settings.json', 'analytic.u16'}
        assert {f.name for f in trial.iterdir()} == expected
        rgb = (trial / 'analytic.u16').read_bytes()
        assert len(rgb) == 6 * len(samples)
        for channel, level in enumerate(levels):
            errors = [pixel[channel] * 4095 / 65535 - level for pixel in struct.iter_unpack('=HHH', rgb)]
            assert sum(e * e for e in errors) / len(errors) < 25, (pattern, channel)
            assert max(map(abs, errors)) < level * 0.5, (pattern, channel)
        assert worker.digest(trial / 'after.png') != worker.digest(trial / 'before.png')
        worker.run(binary, '--develop-base', trial / 'result.dng', root / f'{pattern}.tif', 0)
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
                    (repeat / 'before.png').write_bytes((trial / 'before.png').read_bytes())
                command = '--ai-denoise' if mode == 'direct' else '--ai-denoise-session'
                metrics = worker.run(binary, command, raw, repeat, 'analytic', 50)
                assert metrics['provider'] == ('cached' if mode == 'cached' else 'analytic'), metrics
                files = expected - {'analytic.u16'} if mode == 'direct' else expected
                assert {f.name for f in repeat.iterdir()} == files
                assert worker.digest(repeat / 'before.png') == worker.digest(trial / 'before.png')
                results.append((worker.digest(repeat / 'after.png'), worker.digest(repeat / 'result.dng')))
            assert len(set(results)) == 1 and results[0][0] != worker.digest(trial / 'after.png')
            # Back at zero, a reused original must match the saved, unfiltered
            # result even when the film emulation adds visible grain.
            cached = trial / 'cached'
            for name in ('after.png', 'result.dng'):
                (cached / name).unlink()
            worker.run(binary, '--ai-denoise-session', raw, cached, 'analytic', 0)
            assert worker.digest(cached / 'after.png') == worker.digest(trial / 'before.png')
            assert {f.name for f in cached.iterdir()} == expected
        assert worker.digest(raw) == original
    print('Mathematical model: all four Bayer patterns and X-Trans passed.', flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binary', type=Path)
    expectation = parser.add_mutually_exclusive_group()
    expectation.add_argument('--analytic-only', action='store_true', help='run without a model or AI runtime')
    expectation.add_argument('--require-gpu', action='store_true')
    expectation.add_argument('--software-vulkan', action='store_true',
                        help='with a software-only Vulkan ICD, verify CPU auto-selection and exercise WebGPU explicitly')
    args = parser.parse_args()
    binary = args.binary.resolve()
    gpu = {'darwin': 'coreml', 'win32': 'directml', 'linux': 'webgpu'}[sys.platform]
    with tempfile.TemporaryDirectory() as temporary:
        root = Path(temporary)
        analytic_trials(binary, root)
        if args.analytic_only:
            return
        raw = root / '比較.dng'
        neutral_dng(raw)
        original = worker.digest(raw)
        modes = ['cpu', 'auto', 'webgpu'] if args.software_vulkan else ['cpu', 'auto']
        for mode in modes:
            trial = root / mode
            trial.mkdir()
            metrics = worker.run(binary, '--ai-denoise', raw, trial, mode, '--crop')
            assert metrics['tiles'] == 1, metrics
            selected = metrics['provider']
            if mode != 'auto':
                assert selected == mode, metrics
            elif args.software_vulkan:
                assert selected == 'cpu', metrics
            elif args.require_gpu:
                assert selected == gpu, metrics
            else:
                assert selected in ('cpu', gpu), metrics
            print(f'{mode}: {selected}', flush=True)
            worker.run(binary, '--develop-base', trial / 'result.dng', root / f'{mode}.tif', 0)
            if mode != 'cpu':
                difference = worker.float_cache_difference(root / 'cpu.tif', root / f'{mode}.tif')
                assert difference <= (0 if selected == 'cpu' else 0.01), difference
                print(f'Maximum absolute linear difference: {difference:.6f}')
        # Exercise the full, rectangular comparison. At zero AI strength both views coincide.
        for strength in (0, 100):
            trial = root / str(strength)
            trial.mkdir()
            (trial / 'settings.json').write_text('{"version":1}')
            worker.run(binary, '--ai-denoise', raw, trial, 'auto', str(strength))
            before, after = [trial / name for name in ('before.png', 'after.png')]
            for preview in (before, after):
                assert struct.unpack('>II', preview.read_bytes()[16:24]) == (256, 128)
            reference = worker.digest(root / '0' / 'before.png')
            assert worker.digest(before) == reference
            assert (worker.digest(after) == reference) == (strength == 0)
        assert worker.digest(raw) == original


if __name__ == '__main__':
    main()
