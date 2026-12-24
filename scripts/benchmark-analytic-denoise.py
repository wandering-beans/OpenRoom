#!/usr/bin/env python3
"""Measure a denoise worker on the fixed OpenRoom chart or local raw.pixls.us samples.

Print one JSON record per trial. Requires NumPy for the chart and synthetic scenes. No downloads.
"""
import argparse
import csv
import hashlib
from importlib import import_module
import json
import os
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
from time import perf_counter


def digest(path):
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def call(binary, *args, timings=None):
    env = os.environ.copy()
    # Match the app's one-shot worker for both methods.
    if sys.platform == 'darwin' and args and args[0] == '--ai-denoise-session':
        env.setdefault('MallocLargeCache', '0')
    if timings:
        env['AE_PREVIEW_TIMINGS'] = str(timings)
    start = perf_counter()
    result = subprocess.run([binary, *args], capture_output=True, timeout=900, env=env)
    elapsed = round(1000 * (perf_counter() - start))
    if result.returncode:
        raise RuntimeError(result.stderr.decode(errors='replace')[-500:])
    metrics = json.loads(result.stdout)
    if timings:
        stages = {}
        for path in timings.glob('*.csv'):
            with path.open() as stream:
                for name, micros in csv.reader(stream):
                    if name.startswith('denoise-') or name in ('prepare', 'develop'):
                        stages[name] = stages.get(name, 0) + int(micros)
        metrics['stage_ms'] = {k: round(v / 1000) for k, v in stages.items()}
    return metrics, elapsed


def report(**fields):
    print(json.dumps(fields), flush=True)


def synthetic(methods, sensor, seed, peak=2048):
    import numpy as np
    neutral = import_module('test-highlight-recovery').neutral_dng
    h, w = sensor.shape
    data = sensor
    if seed is not None:
        rng = np.random.default_rng(seed)
        data = (rng.poisson(sensor * peak) + rng.normal(0, 2, sensor.shape)) / peak
    with tempfile.TemporaryDirectory() as temporary:
        source = Path(temporary) / 'chart.dng'
        neutral(source, width=w, height=h)
        raw = np.rint(np.clip(data, 0, 1) * 4095).astype('<u2')
        with source.open('r+b') as stream:
            stream.seek(-raw.nbytes, 2)
            stream.write(raw.tobytes())
        key = digest(source)
        for method, program in methods:
            trial = source.parent / method
            trial.mkdir()
            (trial / 'settings.json').write_text('{"version":1}')
            metrics, _ = call(program, '--ai-denoise-session', source, trial, method, '100')
            cache = trial / ('analytic.u16' if method == 'analytic' else 'inference.u16')
            rgb = np.fromfile(cache, dtype='=u2').reshape(h, w, 3).astype(float) / 65535
            assert digest(source) == key
            yield key, metrics['provider'], raw.astype(float) / 4095, rgb


def chart(binary, manifest, methods):
    import numpy as np
    w, h = manifest['wh']
    y, x = np.ogrid[:h, :w]
    bands = [np.full(w, .18)] + [.18 + .01 * np.sin(2 * np.pi * x[0] / p) for p in manifest['periods_px']]
    reference = np.repeat(bands, h // len(bands), axis=0)
    sensor = reference * np.array([.5, 1., .65])[y % 2 + x % 2]

    def measure(pixels):
        values = []
        for i in range(len(bands)):
            rows = (y >= i * 256 + 64) & (y < i * 256 + 192)
            keep = rows & (x >= 96) & (x < w - 96) & ((x + y) % 2 == 1)
            residual = pixels[keep] - .18
            if i == 0:
                values.extend([float(residual.mean()), float(residual.std())])
            else:
                wave = reference[keep] - .18
                values.append(float((residual * wave).mean() / (wave * wave).mean()))
        return values

    for sample in manifest['samples']:
        seed = sample['seed']
        for key, provider, raw, rgb in synthetic(methods, sensor, seed):
            assert key == sample['input_sha256'], f"Use NumPy {manifest['numpy']} to match the baseline"
            report(seed=seed, provider=provider, input_sha256=key, raw=measure(raw), output=measure(rgb[:, :, 1]))


def scene(binary, sample, source, methods):
    # The resized render is the synthetic target. This is NOT a paired real-ISO test.
    import numpy as np
    worker = import_module('test-develop-worker')
    with tempfile.TemporaryDirectory() as temporary:
        path = Path(temporary) / 'scene.tif'
        call(binary, '--develop-base', source, path, '1440')
        tags = worker.tiff_tags(path)
        frame = np.asarray(worker.float_cache_samples(path)).reshape(tags[257][2], tags[256][2], 4)
    assert digest(source) == sample['sha256']
    height, width = (n - n % 2 for n in frame.shape[:2])
    frame = frame[:height, :width, :3]
    target = np.clip(frame * (.72 / np.percentile(frame, 99)), .005, .95) * np.array([.5, 1., .65])
    y, x = np.ogrid[:height, :width]
    sites = (y, x, y % 2 + x % 2)
    sensor = target[sites]

    def psnr(reference, actual):
        return round(float(-10 * np.log10(np.mean((reference - actual) ** 2))), 3)

    for peak in (512, 2048, 8192):
        for key, provider, raw, rgb in synthetic(methods, sensor, 32, peak):
            report(id=sample['id'], peak=peak, input_sha256=key, provider=provider, raw_db=psnr(sensor, raw),
                   sensor_db=psnr(sensor, rgb[sites]), rgb_db=psnr(target, rgb))


def photo(binary, sample, source, method, attempt, crop):
    with tempfile.TemporaryDirectory() as temporary:
        trial = Path(temporary)
        previous = None
        cache = 'analytic.u16' if method == 'analytic' else 'inference.u16'
        for strength in ([100] if crop else [100, 50]):
            folder = trial / str(strength)
            folder.mkdir()
            if previous:
                for name in ('before.png', cache):
                    (previous / name).rename(folder / name)
            if not crop:
                (folder / 'settings.json').write_text('{"version":1}')
            command = '--ai-denoise' if crop else '--ai-denoise-session'
            extra = ['--crop'] if crop else []
            metrics, ms = call(binary, command, source, folder, method, str(strength), *extra, timings=folder)
            if previous:
                assert metrics['provider'] == 'cached' and metrics['tiles'] == 0
            elif method == 'analytic':
                assert metrics['provider'] == 'analytic' and metrics['tiles'] == 0
            else:
                assert metrics['tiles'] > 0
            dng = folder / 'result.dng'
            opened, _ = call(binary, '--develop-base', dng, folder / 'check.tif', '0' if crop else '384')
            assert (folder / 'check.tif').stat().st_size > 0
            size = None
            if not crop:
                def dimensions(name):
                    with (folder / name).open('rb') as stream:
                        return struct.unpack('>II', stream.read(24)[16:24])
                size = dimensions('before.png')
                assert size == dimensions('after.png')
            assert digest(source) == sample['sha256']
            report(id=sample['id'], method=method, attempt=attempt, crop=crop, strength=strength,
                   wall_ms=ms, png_wh=size, reopened=[opened['width'], opened['height']], **metrics)
            previous = folder


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binary', type=Path)
    parser.add_argument('--compare-ai', type=Path, metavar='OLD_APP', help='old executable with bundled AI to use on Bayer files')
    parser.add_argument('--samples', type=Path, help='directory containing <sample ID>.<extension> instead of the chart')
    parser.add_argument('--ids', nargs='+', type=int, help='IDs from docs/noise-reduction-baseline.json')
    assessment = parser.add_mutually_exclusive_group()
    assessment.add_argument('--scenes', action='store_true', help='simulate noisy Bayer data from resized renders')
    assessment.add_argument('--full', action='store_true', help='measure full photos at 100%% and cached 50%%')
    parser.add_argument('--repeat', type=int, default=1, help='repeat photo trials, alternating method order')
    args = parser.parse_args()
    if args.repeat < 1 or (not args.samples and (args.full or args.scenes or args.ids or args.repeat != 1)):
        parser.error('Use --samples for real photos and a positive --repeat count.')
    if args.scenes and args.repeat != 1:
        parser.error('Scene trials use fixed noise. Omit --repeat.')
    baseline = json.loads((Path(__file__).resolve().parents[1] / 'docs/noise-reduction-baseline.json').read_bytes())
    binary = args.binary.resolve()
    methods = [('analytic', binary)]
    if args.compare_ai:
        methods.append(('auto', args.compare_ai.resolve()))
    if not args.samples:
        chart(binary, baseline['synthetic_green_sites'], methods)
        return
    by_id = {s['id']: s for s in baseline['samples']}
    for key in args.ids or ():
        if key not in by_id:
            parser.error(f'Unknown RAW sample ID {key}.')
    for i in range(args.repeat):
        for key in args.ids or by_id:
            sample = by_id[key]
            source = next((p for p in args.samples.glob(f'{key}.*') if p.is_file() and digest(p) == sample['sha256']), None)
            if not source:
                parser.error(f'No matching file for sample {key} in {args.samples}')
            if args.scenes:
                scene(binary, sample, source.resolve(), methods)
                continue
            for method, program in (reversed(methods) if i % 2 else methods):
                if method != 'auto' or sample['crop'] != 'unsupported_cfa':
                    photo(program, sample, source.resolve(), method, i + 1, not args.full)


if __name__ == '__main__':
    main()
