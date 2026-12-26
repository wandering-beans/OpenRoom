#!/usr/bin/env python3
"""Compare resident workers over the public preview pipe, including the pixel transfer."""
import argparse
from importlib import import_module
import json
import os
from pathlib import Path
import sys
import tempfile
from time import perf_counter

preview = import_module('test-preview-equivalence')
export = import_module('test-develop-worker')


def measure(binary, photo, edits, tiff):
    # Match the desktop foreground worker. Older releases read OpenMP variables
    # during startup and can reduce their own thread count for lightweight work.
    threads = min(8, os.cpu_count() or 4)
    start = perf_counter()
    times = {}
    with preview.worker(binary, threads=threads) as process:
        def frame(label, bound, recipe, **options):
            begin = perf_counter()
            info, _ = preview.render(process, photo, bound, recipe, **options)
            times.setdefault(label, []).append(round((perf_counter() - begin) * 1000, 2))
            return info
        info = frame('open', 1600, {})
        times['open'] = [round((perf_counter() - start) * 1000, 2)]
        assert max(info['width'], info['height']) == 1600
        for i in range(edits):
            frame('exposure', 1600, {'exposure': .05 * (i + 1)})
        for i in range(edits):
            frame('wb', 1600, {'raw_temperature': 4500 + i * 50, 'raw_tint': 5})
        for i in range(edits):
            frame('drag', 384, {'exposure': -.05 * (i + 1)}, shared_draft=True)
        for i in range(edits):
            frame('zoom', 0, {'exposure': .05 * (i + 1)}, region=[240, 260, 640, 480])
        # Pan to the left edge and back at 1:1, keeping exposure fixed. Changes
        # to a stationary tile do not exercise optical bounds or overlap reuse.
        for i in range(edits):
            step = 10 - abs(10 - (i + 1) % 20)
            frame('pan', 0, {'exposure': .05 * edits}, region=[240 - step * 24, 260 - step * 16, 640, 480])
        if hasattr(os, 'wait4'):
            process.terminate()
            _, status, usage = os.wait4(process.pid, 0)
            process.returncode = os.waitstatus_to_exitcode(status)
            times['peak_mib'] = round(usage.ru_maxrss / (1048576 if sys.platform == 'darwin' else 1024), 1)
    if tiff:
        with tempfile.TemporaryDirectory() as temp:
            recipe = Path(temp) / 'settings.json'
            recipe.write_text('{"version":1,"exposure":0.5,"contrast":12}')
            output = Path(temp) / 'out.tif'
            start = perf_counter()
            export.run(binary.resolve(), '--develop-export', photo, output, recipe, 'tiff', threads=threads)
            times['export'] = [round((perf_counter() - start) * 1000, 2)]
            assert output.stat().st_size > 500
    return times


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binary', type=Path)
    parser.add_argument('photos', nargs='+', type=Path)
    parser.add_argument('--baseline', type=Path)
    parser.add_argument('--rounds', type=int, default=3)
    parser.add_argument('--edits', type=int, choices=range(1, 81), default=20, metavar='1..80')
    parser.add_argument('--tiff', action='store_true')
    args = parser.parse_args()
    if args.rounds < 1:
        parser.error('--rounds must be positive')
    builds = [('current', args.binary)]
    if args.baseline:
        builds.append(('baseline', args.baseline))
    for photo in args.photos:
        for run in range(args.rounds):
            for label, binary in builds[::1 if run % 2 else -1]:
                metrics = measure(binary, photo.resolve(), args.edits, args.tiff)
                print(json.dumps(dict(photo=photo.name, build=label, run=run, **metrics)), flush=True)


if __name__ == '__main__':
    main()
