#!/usr/bin/env python3
"""Reject false RAW highlight color using a generated, neutral Bayer exposure ramp."""
import array
import hashlib
import math
from pathlib import Path
import struct
import sys
import tempfile

from importlib import import_module

worker = import_module("test-develop-worker")
resident = import_module("test-preview-equivalence")


def neutral_dng(path, maker='OpenRoom', model='Synthetic Bayer', lens=None, *, private=None,
                width=256, height=128, orientation=1, stagger=False, cfa=(0, 1, 1, 2), samples=None,
                neutral=(.5, 1, .65)):
    assert width >= 4 and width % 2 == 0 and height > 0 and height % 2 == 0
    entries = []

    def tag(code, kind, values):
        if kind == 2:
            data = values.encode() + b'\0'
            count = len(data)
        elif kind in (5, 10):
            pair = '<II' if kind == 5 else '<ii'
            data = b''.join(struct.pack(pair, round(value * 1000000), 1000000) for value in values)
            count = len(values)
        else:
            data = struct.pack('<' + {1: 'B', 3: 'H', 4: 'I'}[kind] * len(values), *values)
            count = len(values)
        entries.append((code, kind, count, data))

    for code, value in [(256, width), (257, height), (273, 0), (278, height), (279, width * height * 2)]:
        tag(code, 4, [value])
    for code, value in [(258, 16), (259, 1), (262, 32803), (277, 1), (50714, 0), (50717, 4095), (50778, 21)]:
        tag(code, 3, [value])
    tag(271, 2, maker)
    tag(272, 2, model)
    if orientation != 1:
        tag(274, 3, [orientation])
    tag(50708, 2, f'{maker} {model}')
    period = math.isqrt(len(cfa))
    assert period ** 2 == len(cfa)
    tag(33421, 3, [period, period])
    tag(33422, 1, cfa)
    tag(50706, 1, [1, 4, 0, 0])
    tag(50707, 1, [1, 1, 0, 0])
    if neutral is not None:
        tag(50728, 5, neutral)
    # XYZ-to-sRGB matrix scaled by sensor sensitivity; neutral samples clip G, then B, then R.
    tag(50721, 10, [1.620227, -.768569, -.249266, -.969266, 1.876011, .041556, .03617, -.132616, .687696])
    # The optional EXIF subdirectory describes the lens on this synthetic exposure.
    if lens:
        tag(34665, 4, [0])
    if private is not None:
        tag(37386, 5, [35])
        tag(50740, 1, private)
    entries.sort()
    data_offset = 8 + 2 + 12 * len(entries) + 4
    extra = bytearray()
    directory = bytearray(struct.pack('<H', len(entries)))
    for code, kind, count, data in entries:
        if len(data) > 4:
            packed = struct.pack('<I', data_offset + len(extra))
            extra.extend(data)
        else:
            packed = data.ljust(4, b'\0')
        directory.extend(struct.pack('<HHI', code, kind, count) + packed)
    if lens:
        exif_offset = data_offset + len(extra)
        pointer = next(i for i, entry in enumerate(entries) if entry[0] == 34665)
        struct.pack_into('<I', directory, 2 + 12 * pointer + 8, exif_offset)
        values = exif_offset + 2 + 3 * 12 + 4
        name = lens.encode() + b'\0'
        extra += struct.pack('<H', 3)
        for code, kind, count, address in ((33437, 5, 1, values), (37386, 5, 1, values + 8),
                                           (42036, 2, len(name), values + 16)):
            extra += struct.pack('<HHII', code, kind, count, address)
        extra += bytes(4) + struct.pack('<IIII', 8, 1, 60, 1) + name
    for index, entry in enumerate(entries):
        if entry[0] == 273:
            struct.pack_into('<I', directory, 2 + 12 * index + 8, data_offset + len(extra))
    with path.open('wb') as output:
        output.write(b'II*\0' + struct.pack('<I', 8) + directory + bytes(4) + extra)
        if samples is not None:
            data = array.array('H', samples)
            assert len(data) == width * height
            if sys.byteorder != 'little':
                data.byteswap()
            data.tofile(output)
            return
        pixels = bytearray()
        # The Bayer ramp repeats every two rows, even in a large sensor fixture.
        for y in range(2):
            for x in range(width):
                sensitivity = [[.5, 1], [1, .65]][y % 2][x % 2]
                exposure = .1 + 3.9 * (x // 2) / (width // 2 - 1)
                pixels.extend(struct.pack('<H', min(4095, round(exposure * sensitivity * 4095))))
        for y in range(height // 2):
            if stagger:
                shift = 4 * (y % (width // 2))
                row = width * 2
                output.write(pixels[shift:row] + pixels[:shift] + pixels[row+shift:] + pixels[row:row+shift])
            else:
                output.write(pixels)


def float_pixels(path):
    data = path.read_bytes()
    endian = '<' if data[:2] == b'II' else '>'
    tags = worker.tiff_tags(path)

    def values(tag):
        kind, count, value = tags[tag]
        code, size = {3: ('H', 2), 4: ('I', 4)}[kind]
        packed = struct.pack(endian + 'I', value) if count * size <= 4 else data[value:value + count * size]
        return struct.unpack_from(endian + code * count, packed)

    assert values(259) == (1,) and values(277) == (4,)
    assert all(value == 32 for value in values(258)) and all(value == 3 for value in values(339))
    samples = array.array('f')
    for offset, count in zip(values(273), values(279)):
        samples.frombytes(data[offset:offset + count])
    if (endian == '<') != (sys.byteorder == 'little'):
        samples.byteswap()
    return samples


def check_clipping_boundary(process, directory):
    # R and B are clipped. Step G by one 12-bit code per stripe up to white.
    source = directory / 'clipping.dng'
    width, height = 192 * 16, 64
    samples = (3904 + x // 16 if (x + y) % 2 else 4095 for y in range(height) for x in range(width))
    neutral_dng(source, width=width, height=height, samples=samples)
    info, pixels = resident.render(process, source, 0, {'exposure': -2})
    stride = info['width'] * 4
    start = info['height'] // 2 * stride
    row = pixels[start:start + stride]
    assert max(row[:3]) - min(row[:3]) > 30, 'saturated color lost before clipping'
    assert max(row[-4:-1]) - min(row[-4:-1]) <= 3, 'fully clipped highlight acquired false color'
    jump = max(abs(a - b) for a, b in zip(row, row[4:]))
    assert jump <= 4, ('visible color boundary at -2 EV', jump)


def main():
    binary = Path(sys.argv[1]).resolve()
    with tempfile.TemporaryDirectory(prefix='highlight-regression-') as temporary:
        directory = Path(temporary)
        source = directory / 'neutral.dng'
        neutral_dng(source)
        original = hashlib.sha256(source.read_bytes()).digest()
        for bound in [384, 1600, 0]:
            output = directory / f'{bound}.tif'
            info = worker.run(binary, '--develop-base', source, output, bound)
            pixels = float_pixels(output)
            assert all(math.isfinite(value) for value in pixels)
            width, height = info['width'], info['height']
            for x in [width // 5, width // 2, width * 4 // 5]:
                index = ((height // 2) * width + x) * 4
                rgb = pixels[index:index + 3]
                assert max(rgb) - min(rgb) < .02, (bound, x, list(rgb), 'neutral highlight acquired false color')
            assert max(pixels) > 1.1, 'highlight repair must retain floating-point headroom'
        with resident.worker(binary) as process:
            check_clipping_boundary(process, directory)
            for bound in [384, 1600, 0]:
                for settings in [{}, {'exposure': -2, 'highlights': -80},
                                 {'exposure': -2, 'sharpen': 40, 'noise_luma': 15}]:
                    info, pixels = resident.render(process, source, bound, settings)
                    for x in [info['width'] // 5, info['width'] // 2, info['width'] * 4 // 5]:
                        index = (info['height'] // 2 * info['width'] + x) * 4
                        rgb = pixels[index:index + 3]
                        assert max(rgb) - min(rgb) <= 3, (bound, settings, list(rgb), 'display tone added false color')
        assert hashlib.sha256(source.read_bytes()).digest() == original
    print('Neutral RAW highlights: no false color at 384px, 1600px and full size; headroom and source retained.')


if __name__ == '__main__':
    main()
