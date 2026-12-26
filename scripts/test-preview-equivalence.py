#!/usr/bin/env python3
"""Compare resident preview pixels before/after an optimization, including cache invalidation."""
import argparse
from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import threading
import subprocess


@contextmanager
def worker(binary, *, threads=4):
    process = subprocess.Popen(
        [str(binary.resolve()), '--rtengine-resident'], stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        env={**os.environ, 'OMP_NUM_THREADS': str(threads), 'OMP_MAX_ACTIVE_LEVELS': '1'},
    )
    try:
        yield process
    finally:
        process.terminate()
        process.wait(timeout=10)


def request_frame(process, source, bound, settings, *, region=None, shared_draft=False,
                  prepare=False, camera_saturation=None):
    timed_out = threading.Event()
    def timeout():
        timed_out.set()
        process.kill()
    timer = threading.Timer(120, timeout)
    timer.start()
    try:
        request = {'source': str(source.resolve()), 'bound': bound, 'settings': settings, 'bytes': 0}
        if region is not None:
            request['region'] = region
        if shared_draft:
            request['shared_draft'] = True
        if prepare:
            request['prepare'] = True
        if camera_saturation is not None:
            request['camera_saturation'] = camera_saturation
        process.stdin.write(json.dumps(request).encode() + b'\n')
        process.stdin.flush()
        line = process.stdout.readline()
        if not line:
            raise RuntimeError(f'{process.args[0]} stopped while rendering {source.name} at {bound}px')
        header = json.loads(line)
        assert not header.get('error'), header
        info = header['base' if prepare else 'info']
        assert 0 < info['width'] * info['height'] <= 120000000
        assert header['bytes'] == info['width'] * info['height'] * (16 if prepare else 4)
        pixels = process.stdout.read(header['bytes'])
        assert len(pixels) == header['bytes'], 'Truncated resident preview'
        return header, pixels
    finally:
        timer.cancel()
        timer.join()
        if timed_out.is_set():
            raise TimeoutError(f'Resident preview exceeded 120 seconds: {source.suffix}, bound={bound}, {settings}')


def render(process, source, bound, settings, **options):
    header, pixels = request_frame(process, source, bound, settings, **options)
    return header['info'], pixels


def compare_raw_layout(before, after, photos, bounds):
    """Compare two different demosaicers. Pixel equivalence remains the default test."""
    for source in photos:
        for bound in bounds:
            old, a = request_frame(before, source, bound, {})
            new, b = request_frame(after, source, bound, {})
            for key in ('source_width', 'source_height', 'width', 'height', 'lens_profiles', 'auto_ca_supported'):
                expected, actual = old['base'].get(key), new['base'].get(key)
                assert actual == expected, (source.name, bound, key, expected, actual)
            for key in ('width', 'height'):
                assert old['info'][key] == new['info'][key], (source.name, bound, key)
            assert len(a) == len(b)
            # Sample the centers of an evenly spaced grid. Exclude alpha.
            width, height = new['info']['width'], new['info']['height']
            step = max(1, bound // 256)
            errors = []
            for y in range(min(step // 2, height - 1), height, step):
                for x in range(min(step // 2, width - 1), width, step):
                    pos = (y * width + x) * 4
                    errors.extend(abs(a[i] - b[i]) for i in range(pos, pos + 3))
            print(json.dumps(dict(source=source.name, bound=bound, size=[width, height],
                                  mean_rgb_error=round(sum(errors) / len(errors), 3))), flush=True)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('before', type=Path)
    parser.add_argument('after', type=Path)
    parser.add_argument('photos', type=Path, nargs='+')
    parser.add_argument('--compare-raw-layout', action='store_true',
                        help='Require matching RAW dimensions, lens profiles and CA support. Report RGB differences.')
    parser.add_argument('--bound', action='append', type=int, choices=(384, 1600, 4096),
                        help='Limit RAW layout comparison to this size. Can be repeated.')
    args = parser.parse_args()
    if args.bound and not args.compare_raw_layout:
        parser.error('--bound requires --compare-raw-layout')
    detail = {'version': 1, 'exposure': .5, 'contrast': 12, 'highlights': -25,
              'shadows': 20, 'vibrance': 15, 'sharpen': 40, 'noise_luma': 15,
              'noise_color': 10, 'texture': 15, 'clarity': 10}
    recipes = [
        {'version': 1}, detail, {**detail, 'exposure': -.25},
        {**detail, 'sharpen': 65}, {**detail, 'sharpen_radius': 2, 'sharpen_masking': 35},
        {**detail, 'noise_luma': 25}, {**detail, 'noise_color': 25},
        {**detail, 'raw_temperature': 5500, 'raw_tint': 15},
        {**detail, 'sharpen': 0}, {'version': 1}, detail,
        {**detail, 'crop': [.1, .1, .8, .8], 'angle': 3},
    ]
    with worker(args.before) as before, worker(args.after) as after:
        if args.compare_raw_layout:
            return compare_raw_layout(before, after, args.photos, args.bound or (384, 1600, 4096))
        for source in args.photos:
            original = hashlib.sha256(source.read_bytes()).digest()
            for bound in [1600, 0]:
                changed_samples = 0
                maximum_difference = 0
                for index, recipe in enumerate(recipes):
                    expected_info, expected = render(before, source, bound, recipe)
                    actual_info, actual = render(after, source, bound, recipe)
                    for key in ['width', 'height']:
                        assert expected_info[key] == actual_info[key], (source.name, bound, index, key)
                    if expected != actual:
                        differences = [abs(a - b) for a, b in zip(expected, actual) if a != b]
                        # The reference engine itself varies at rounding boundaries with denoising.
                        assert recipe.get('noise_luma', 0) > 0
                        assert max(differences) <= 1, (source.name, bound, index, max(differences))
                        assert len(differences) <= len(expected) / 100000, (source.name, bound, index, len(differences))
                        changed_samples += len(differences)
                        maximum_difference = max(maximum_difference, max(differences))
                    else:
                        for key in ['histogram', 'clipped_shadows', 'clipped_highlights']:
                            assert expected_info[key] == actual_info[key], (source.name, bound, index, key)
                print(json.dumps({'source': source.name, 'bound': bound, 'recipes': len(recipes),
                                  'changed_channel_samples': changed_samples,
                                  'maximum_8bit_difference': maximum_difference}), flush=True)
            assert hashlib.sha256(source.read_bytes()).digest() == original, 'Source changed'


if __name__ == '__main__':
    main()
