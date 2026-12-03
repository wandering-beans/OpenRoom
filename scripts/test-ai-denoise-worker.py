#!/usr/bin/env python3
"""Compare the automatic denoise worker against its CPU reference on a small Bayer DNG."""
import argparse
from importlib import import_module
from pathlib import Path
import struct
import sys
import tempfile

worker = import_module('test-develop-worker')
neutral_dng = import_module('test-highlight-recovery').neutral_dng


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binary', type=Path)
    expectation = parser.add_mutually_exclusive_group()
    expectation.add_argument('--require-gpu', action='store_true')
    expectation.add_argument('--software-vulkan', action='store_true',
                        help='with a software-only Vulkan ICD, verify CPU auto-selection and exercise WebGPU explicitly')
    args = parser.parse_args()
    binary = args.binary.resolve()
    gpu = {'darwin': 'coreml', 'win32': 'directml', 'linux': 'webgpu'}[sys.platform]
    with tempfile.TemporaryDirectory() as temporary:
        root = Path(temporary)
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
