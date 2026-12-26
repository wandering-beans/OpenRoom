#!/usr/bin/env python3
"""Exercise sensor, profile, lens and tile contracts through the shipped workers."""
import argparse
from importlib import import_module
import json
import math
import os
from pathlib import Path
import random
import struct
import subprocess
import tempfile
import zlib


fixtures = import_module("test-highlight-recovery")
worker = import_module("test-develop-worker")
resident = import_module("test-preview-equivalence")
CFAS = [('Synthetic Bayer', (0, 1, 1, 2)),
        ('X-Trans', tuple(map(int, '110112112110201021112110110112021201')))]


def render(process, source, bound, settings, **options):
    info, pixels = resident.render(process, source, bound, settings, **options)
    info.pop('elapsed_ms')
    return info, pixels


def profile(path, offset):
    matrix = [1.620227, -.768569, -.249266, -.969266, 1.876011, .041556,
              .03617, -.132616, .687696]
    entries = [
        (50721, 10, 9, b''.join(struct.pack('<ii', round(v * 1000000), 1000000) for v in matrix)),
        (50778, 3, 1, struct.pack('<H', 21)),
        # A single value plane exercises the four-pixel DCP interpolation path.
        (50937, 4, 3, struct.pack('<3I', 6, 3, 1)),
        (50938, 11, 54, b''.join(struct.pack('<3f', (h - 2) * s, 1 + h*s*.01, 1 - s*.02)
                                 for h in range(6) for s in range(3))),
        (51109, 10, 1, struct.pack('<ii', offset, 1)),
    ]
    start = 8 + 2 + len(entries) * 12 + 4
    directory, extra = bytearray(struct.pack('<H', len(entries))), bytearray()
    for tag, kind, count, data in entries:
        value = data.ljust(4, b'\0') if len(data) <= 4 else struct.pack('<I', start + len(extra))
        directory.extend(struct.pack('<HHI', tag, kind, count) + value)
        if len(data) > 4:
            extra.extend(data)
    path.write_bytes(b'II*\0' + struct.pack('<I', 8) + directory + bytes(4) + extra)


def check_packaged_profile(binary, directory):
    os.environ.pop('OPENROOM_CAMERA_ARCHIVE', None)
    os.environ.pop('OPENROOM_CAMERA_PROFILES', None)
    source = directory / 'm50.dng'
    fixtures.neutral_dng(source, 'Canon', 'Canon EOS M50')
    info = worker.run(binary, '--develop-base', source, directory / 'm50.tif', 128)
    assert info['color_note'] == 'Canon EOS M50 / CANON EOS M50', info['color_note']
    print('Bundled Canon EOS M50 DCP is active.')


def check_replaced_source(binary, directory):
    source, replacement = directory / 'original.dng', directory / 'replacement.dng'
    fixtures.neutral_dng(source)
    fixtures.neutral_dng(replacement, samples=[1250] * (256 * 128))
    original = source.stat()
    os.utime(replacement, ns=(original.st_atime_ns, original.st_mtime_ns))
    assert replacement.stat().st_size == original.st_size
    with resident.worker(binary) as running, resident.worker(binary) as reference:
        before = render(running, source, 384, {})
        os.replace(replacement, source)
        expected = render(reference, source, 384, {})
        assert before[1] != expected[1]
        assert render(running, source, 384, {}) == expected, 'Reused a replaced RAW stage'
        assert render(running, source, 1600, {}) == render(reference, source, 1600, {}), 'Reused a replaced sensor'
    print('Same-size RAW replacement with preserved modification time detected.')


def check_profile(binary, directory):
    source = directory / 'neutral.dng'
    fixtures.neutral_dng(source)
    base = worker.run(binary, '--develop-base', source, directory / 'neutral.tif', 128)
    camera = base['raw']['camera']
    assert 'Synthetic Bayer' in camera and base['auto_ca_supported'], base
    assert base['source_width'] > base['width'] == 128
    samples = []
    for offset in (0, 1):
        profile(directory / f'{camera}.dcp', offset)
        target = directory / f'gain-{offset}.tif'
        info = worker.run(binary, '--develop-base', source, target, 128)
        pixels = worker.float_cache_samples(target)
        assert len(pixels) == info['width'] * info['height'] * 4
        assert all(map(math.isfinite, pixels)) and all(v == 1 for v in pixels[3::4])
        assert info['raw']['profile_signature']
        samples.append(pixels)
    error = max(abs(b - a * 2) for i, (a, b) in enumerate(zip(*samples)) if i % 4 != 3)
    assert error < 1e-5, ('DCP +1 EV must apply exactly once', error)
    with resident.worker(binary) as process:
        path = directory / f'{camera}.dcp'
        for size, prepare in [(1600, False), (128, False), (1600, True)]:
            def current():
                return resident.request_frame(process, source, size, {}, prepare=prepare)[1]
            original = current()
            assert current() == original
            old = path.stat()
            profile(path, 0)
            os.utime(path, ns=(old.st_atime_ns, old.st_mtime_ns))
            assert current() != original, ('resident profile did not reload', size, prepare)
            profile(path, 1)
            assert current() == original
        for bound in (384, 1600, 0):
            initial = render(process, source, bound, {})
            for edit in [{'ca_auto': True}, {'raw_temperature': 4300}, {'raw_temperature': 6800, 'raw_tint': 20},
                         {'exposure': -1, 'sharpen': 40, 'noise_luma': 15}]:
                changed = render(process, source, bound, edit)
                assert changed == render(process, source, bound, edit)
                if not edit.get('ca_auto'):
                    assert changed[1] != initial[1], edit
                assert initial == render(process, source, bound, {}), ('stale sensor state', edit)
    print(f'DCP +1 EV maximum error {error:.8g}, reversible CA, WB and detail edits.')


def check_lenses(binary, directory):
    canon = ('Canon', 'Canon EOS 5DS R')
    cases = [(*canon, f'EF24-105mm f/4L IS{generation} USM', f'Canon Canon EF 24-105mm f/4L IS{generation} USM')
             for generation in ('', ' II')]
    cases += [
        (*canon, 'SP 24-70mm f/2.8 Di VC USD', 'Tamron Tamron SP 24-70mm f/2.8 Di VC USD'),
        ('NIKON CORPORATION', 'NIKON D750', 'AF-S NIKKOR 24-70mm f/2.8G ED',
         'Nikon Nikon AF-S Zoom-Nikkor 24-70mm f/2.8G ED'),
        ('NIKON CORPORATION', 'NIKON D500', 'AF-S Nikkor 70-200mm f/4G ED VR',
         'Nikon Nikon AF-S VR Zoom-Nikkor 70-200mm f/4G IF-ED'),
        ('SONY', 'ILCE-7M3', 'FE 35mm F1.4 GM', 'Sony FE 35mm f/1.4 GM (SEL35F14GM)'),
        ('Canon', 'Canon EOS M50', 'EF 50mm f/1.8 II', 'Canon Canon EF 50mm f/1.8 MkII'),
    ]
    for i, (maker, model, lens, expected) in enumerate(cases):
        source = directory / f'lens-{i}.dng'
        fixtures.neutral_dng(source, maker, model, lens)
        info = worker.run(binary, '--develop-base', source, directory / f'lens-{i}.tif', 384)
        profiles = info.get('lens_profiles', [])
        auto = [name for name, flags in profiles if len(profiles) == 1 or flags & 8]
        assert auto == [expected], (lens, profiles)
    with resident.worker(binary) as process:
        # No matching generation in the database. The original model is different.
        source = directory / 'unknown-generation.dng'
        fixtures.neutral_dng(source, 'SONY', 'ILCE-7M3', 'FE 70-200mm F2.8 GM OSS II')
        info, pixels = resident.request_frame(process, source, 0, {})
        assert not info['base'].get('lens_profiles')
        assert pixels == render(process, source, 0, {'lens_profile': False})[1]

        # A saved manual choice must survive a camera reporting only the base model.
        source = directory / 'lens-variants.dng'
        fixtures.neutral_dng(source, 'Canon', 'Canon EOS M50', 'EF70-200mm f/2.8L IS USM')
        info, automatic = resident.request_frame(process, source, 0, {})
        prefix = 'Canon Canon EF 70-200mm f/2.8L IS '
        models = {prefix + s for s in ('USM', 'II USM', 'USM + EF 1.4x extender',
                                        'USM + EF 2x II extender', 'II USM + EF 2x extender III')}
        profiles = info['base']['lens_profiles']
        assert {name for name, _ in profiles} == models, profiles
        assert [name for name, flags in profiles if flags & 8] == [prefix + 'USM']
        disabled = render(process, source, 0, {'lens_profile': False})[1]
        for name in sorted(models):
            pixels = render(process, source, 0, {'lens_model': name})[1]
            assert pixels != disabled and (pixels == automatic) == (name == prefix + 'USM'), name
        assert automatic == render(process, source, 0, {})[1]

        # The legacy matcher treated the converter generation as the lens generation.
        # Honor an explicit saved choice, but never attach the converter automatically.
        source = directory / 'saved-extender.dng'
        fixtures.neutral_dng(source, 'Canon', 'Canon EOS M50', 'EF70-200mm f/2.8L IS III USM')
        info, original = resident.request_frame(process, source, 0, {})
        assert not info['base'].get('lens_profiles')
        saved = prefix + 'II USM + EF 2x extender III'
        for bound in (384, 1600, 0):
            disabled = {'lens_profile': False}
            for model in (None, saved, None):
                info, pixels = resident.request_frame(process, source, bound, {**disabled, 'lens_model': model})
                assert list(dict(info['base'].get('lens_profiles', []))) == ([saved] if model else [])
                assert pixels == original
        info, manual = resident.request_frame(process, source, 0, {'lens_model': saved})
        assert saved in dict(info['base']['lens_profiles']) and manual != original
        assert render(process, source, 0, {'lens_model': 'Canon Canon EF 50mm f/1.8'})[1] == original
        assert render(process, source, 0, {})[1] == original

        # A one-shot library preview uses the same sensor controls as the editor, in one pass.
        source = directory / 'adjusted.dng'
        fixtures.neutral_dng(source, 'Canon', 'Canon EOS M50', 'EF70-200mm f/2.8L IS USM',
                             width=712, height=396)
        edits = {'lens_model': prefix + 'II USM', 'exposure': .5, 'raw_temperature': 5400,
                 'raw_tint': 13, 'contrast': 4}
        recipe = directory / 'adjusted.json'
        recipe.write_text(json.dumps(edits))
        for bound in (384, 1600):
            expected, rgba = render(process, source, bound, edits, camera_saturation=1.12)
            output = directory / f'adjusted-{bound}.rgb'
            with tempfile.TemporaryDirectory(dir=directory) as timings:
                result = subprocess.run([binary, '--develop-library-preview', source, output, recipe, str(bound), '1.12'],
                                        env={**os.environ, 'AE_PREVIEW_TIMINGS': timings},
                                        capture_output=True, check=True, timeout=60)
                assert next(Path(timings).glob('*.csv')).read_text().count('sensor-project,') == 1
            info = json.loads(result.stdout)
            assert all(info[key] == value for key, value in expected.items())
            rgb = output.read_bytes()
            assert all(rgb[i::3] == rgba[i::4] for i in range(3))

        # Lensfun can split distortion, TCA and vignetting across sensor sizes.
        for maker, camera, lens in [('SONY', 'ILCE-6000', 'FE 50mm f/2.8 Macro'),
                                   ('Canon', 'Canon EOS M50', 'EF35mm f/2 IS USM')]:
            source = directory / f'{maker}-crop.dng'
            fixtures.neutral_dng(source, maker, camera, lens)
            info, pixels = resident.request_frame(process, source, 0, {})
            profiles = info['base']['lens_profiles']
            selected, = [(name, flags) for name, flags in profiles if len(profiles) == 1 or flags & 8]
            assert selected[1] & 7 == 7, profiles
            assert pixels == render(process, source, 0, {'lens_model': selected[0]})[1]
            assert pixels != render(process, source, 0, {'lens_profile': False})[1]
    # Pentax DNGs can carry only a K-mount ID, with their own byte order.
    def pentax_note(order, marker):
        return b'PENTAX \0' + marker + struct.pack(order + 'HHHI4sI', 1, 0x3f, 1, 4, b'\x07\xd6', 0)
    lens = ['Pentax smc Pentax-DA 35mm f/2.4 AL']
    little = pentax_note('<', b'II')
    for i, (note, expected) in enumerate([(little, lens), (pentax_note('>', b'MM'), lens), (little[:11], [])]):
        source = directory / f'pentax-{i}.dng'
        fixtures.neutral_dng(source, 'RICOH IMAGING COMPANY, LTD.', 'PENTAX K-1', private=note)
        info = worker.run(binary, '--develop-base', source, directory / f'pentax-{i}.tif', 384)
        names = [name for name, _ in info.get('lens_profiles', [])]
        assert names == expected, names
    print('Canon, Tamron, Nikon, Sony and Pentax lens records, generations and saved choices match.')


def check_decode_errors(binary, directory):
    source = directory / 'sensor.dng'
    output = directory / 'sensor.tif'
    fixtures.neutral_dng(source)
    data = bytearray(source.read_bytes())
    count, = struct.unpack_from('<H', data, 8)
    compression = next(p + 8 for p in range(10, 10+12*count, 12)
                       if struct.unpack_from('<H', data, p)[0] == 259)
    for unsupported in [True, False]:
        struct.pack_into('<H', data, compression, 65000 if unsupported else 1)
        source.write_bytes(data if unsupported else data[:-40])
        result = subprocess.run([binary, '--develop-base', source, output, '384'],
                                capture_output=True, timeout=30)
        assert result.returncode and not output.exists()
        assert (b'RAW camera/encoding is not supported' in result.stderr) == unsupported, result.stderr
    print('Only unsupported encodings qualify for a camera preview fallback.')


def add_dng_ifd(data, tags, strips, shorts):
    def append(block):
        if len(data) % 2:
            data.append(0)
        offset = len(data)
        data.extend(block)
        return offset

    def field(kind, values):
        code = 'H' if kind == 3 else 'I'
        packed = struct.pack(f'<{len(values)}{code}', *values)
        return kind, len(values), append(packed) if len(packed) > 4 else int.from_bytes(packed, 'little')

    entries = tags.copy()
    entries.update({tag: field(3, values) for tag, values in shorts.items()})
    offsets = [append(strip) for strip in strips]
    sizes = list(map(len, strips))
    # TIFF allows SHORT strip offsets and SHORT byte counts for either layout.
    if 322 in entries:
        for tag in (273, 278, 279):
            entries.pop(tag, None)
        entries[324] = field(4, offsets)
        entries[325] = field(3 if max(sizes) < 65536 else 4, sizes)
    else:
        entries[273] = field(3 if max(offsets) < 65536 else 4, offsets)
        entries[279] = field(3 if max(sizes) < 65536 else 4, sizes)
    body = b''.join(struct.pack('<HHII', tag, *entry) for tag, entry in sorted(entries.items()))
    return append(struct.pack('<H', len(entries)) + body + bytes(4))


def check_dng_encodings(process, directory):
    width, height = 258, 128
    source = directory / 'bayer.dng'
    samples = [(3*x + 7*y) % 512 + 32 for y in range(height) for x in range(width)]
    fixtures.neutral_dng(source, model='Encoded sensor', width=width, height=height, samples=samples)
    tags = worker.tiff_tags(source)
    tags[254] = (4, 1, 0)
    tags[50717] = (3, 1, 1023)
    offset = tags[273][2]
    original = source.read_bytes()
    header, mosaic = original[:offset], original[offset:]

    def frame(name, entries, strips, shorts, prefix=header):
        data = bytearray(prefix)
        root = add_dng_ifd(data, entries, strips, shorts)
        struct.pack_into('<I', data, 4, root)
        path = directory / f'{name}.dng'
        path.write_bytes(data)
        reply, pixels = resident.request_frame(process, path, 0, {}, prepare=True)
        return reply['base']['width'], reply['base']['height'], pixels

    expected = frame('bayer', tags, [mosaic], {})
    # Both depths leave four padding bits at the end of each scanline.
    for bits in (10, 14):
        packed = bytearray()
        for start in range(0, len(samples), width):
            row = ''.join(f'{v:0{bits}b}' for v in samples[start:start+width]) + '0000'
            packed.extend(int(row, 2).to_bytes(len(row) // 8, 'big'))
        assert frame(f'packed-{bits}', tags, [packed], {258: [bits]}) == expected, f'{bits}-bit row padding'

    dual = b''.join(struct.pack('<HH', v, 512) for v in samples)
    paired = {258: [16]*2, 277: [2], 284: [1], 50714: [0, 80], 50717: [1023, 800]}
    assert frame('dual-cfa', tags, [dual], paired) == expected, 'two-sample CFA'

    # Two 144-pixel tiles. Ignore the right-hand padding of the second tile.
    tiles = []
    for x in (0, 144):
        rows = (mosaic[i:i+width*2] for i in range(0, len(mosaic), width*2))
        tiles.append(b''.join(row[x*2:x*2+288].ljust(288, b'\0') for row in rows))
    assert frame('tiled', tags, tiles, {322: [144], 323: [height]}) == expected, 'tiled byte counts'

    # A reduced RGB preview points to primary Bayer and enhanced LinearRaw SubIFDs.
    camera = {k: tags.pop(k) for k in (271, 272, 50706, 50707, 50708, 50721, 50728, 50778)}
    data = bytearray(header)
    primary = add_dng_ifd(data, tags, [mosaic], {})
    rgb = {258: [8]*3, 259: [1], 277: [3], 284: [1]}
    enhanced = add_dng_ifd(data, {254: (4, 1, 16)}, [bytes([90]) * width * height * 3],
                           {**rgb, 256: [width], 257: [height], 262: [34892], 278: [height]})
    root = {**camera, 50706: (1, 4, 0x0601), 254: (4, 1, 1), 330: (4, 2, len(data))}
    preview = {**rgb, 256: [64], 257: [32], 262: [2], 278: [32]}
    for first, order in [('primary', (primary, enhanced)), ('enhanced', (enhanced, primary))]:
        prefix = data + struct.pack('<II', *order)
        assert frame(f'{first}-first', root, [bytes(64*32*3)], preview, prefix) == expected, first

    camera[50707] = (1, 4, 0x0401)  # Floating-point samples require DNG 1.4.
    floats = {**rgb, 256: [width], 257: [height], 258: [32]*3, 262: [34892],
              278: [height], 339: [3]*3, 50717: [1]*3}
    rows = [b''.join(struct.pack('<3f', .1 + x/1023, .1 + y/255, .1 + (x+y)/1023)
                     for x in range(width)) for y in range(height)]
    expected = frame('float-plain', camera, [b''.join(rows)], floats)
    # Predictor 3 stores byte planes MSB first and subtracts the preceding RGB triplet.
    predicted = []
    for row in rows:
        planes = b''.join(row[i::4] for i in (3, 2, 1, 0))
        predicted.append(bytes((a - b) & 255 for a, b in zip(planes, bytes(3) + planes)))
    rows_per_strip = 48  # The last strip has only 32 rows.
    strips = [zlib.compress(b''.join(predicted[i:i+rows_per_strip])) for i in range(0, height, rows_per_strip)]
    compressed = {**floats, 259: [8], 278: [rows_per_strip], 317: [3]}
    assert frame('float-deflate', camera, strips, compressed) == expected, 'Deflate strips'
    print('Padded 10/14-bit Bayer, two-sample CFA, both SubIFD orders and Deflate strips match their controls.')


def check_dng_defaults(binary, directory):
    width, height = 256, 128
    source = directory / 'offset.dng'
    cfa = CFAS[1][1]
    fixtures.neutral_dng(source, model='Offset sensor', cfa=cfa, width=width, height=height)
    tags = worker.tiff_tags(source)
    header = source.read_bytes()[:tags[273][2]]

    def write_dng(path, pixels, omitted, shorts):
        # Reuse the fixture's calibration and point the header at a replacement directory.
        data = bytearray(header)
        entries = {k: v for k, v in tags.items() if k not in omitted}
        root = add_dng_ifd(data, entries, [pixels], shorts)
        struct.pack_into('<I', data, 4, root)
        path.write_bytes(data)

    def check(name, pixels, omitted, shorts, size, expected=.25):
        write_dng(source, pixels, omitted, shorts)
        output = directory / f'{name}.tif'
        info = worker.run(binary, '--develop-base', source, output, 0)
        assert (info['width'], info['height']) == size, info
        samples = worker.float_cache_samples(output)
        assert len(samples) == size[0] * size[1] * 4 and all(map(math.isfinite, samples)), name
        error = max(abs(v - expected) for i, v in enumerate(samples) if i % 4 != 3)
        assert error < .001, (name, error)

    # Float RGB omits WhiteLevel. Only the requested crop is exposed.
    rgb = struct.pack('<3f', .125, .25, .1625)
    linear = b''.join(rgb if 20 <= x < 236 and 10 <= y < 118 else bytes(12)
                      for y in range(height) for x in range(width))
    check('linear', linear, (33421, 33422, 50717),
          {258: [32]*3, 262: [34892], 277: [3], 339: [3]*3, 50714: [0]*3,
           50829: [8, 16, 120, 240], 50719: [4, 2], 50720: [216, 108]}, (216, 108))

    two_channel = directory / 'two-channel.dng'
    write_dng(two_channel, bytes(width * height * 4), (33421, 33422),
              {258: [16, 16], 262: [34892], 277: [2], 50714: [0, 0]})
    with resident.worker(binary) as process:
        try:
            render(process, two_channel, 0, {})
        except AssertionError as error:
            reply, = error.args
            assert reply['bytes'] == 0 and 'RAW camera/encoding is not supported' in reply['error'], reply
        else:
            raise AssertionError('Accepted two-channel LinearRaw')
        # Reject a zero or negative sensor range before it becomes a solid white
        # or black frame. A valid photo must still render in the same worker.
        for channels, kind in [(1, 1), (3, 34892)]:
            bad = directory / f'invalid-levels-{kind}.dng'
            write_dng(bad, bytes(width * height * channels * 2), (33421, 33422),
                      {258: [16] * channels, 262: [kind], 277: [channels],
                       50713: [2, 2], 50714: [128, 0, 0, 0] * channels, 50717: [128] * channels})
            try:
                render(process, bad, 0, {})
            except AssertionError as error:
                reply, = error.args
                assert reply['bytes'] == 0 and 'black or white level' in reply['error'], reply
            else:
                raise AssertionError(f'Accepted invalid black level for {kind}')
        info, _ = render(process, source, 0, {})
        assert (info['width'], info['height']) == (216, 108), info
        check_dng_encodings(process, directory)

    # Monochrome DNGs have no ColorMatrix or CFA. The repeat pattern starts at ActiveArea.
    levels = (0, 128, 256, 384)
    mono = b''.join(struct.pack('<H', 1024 + 3 * levels[((y - 1) % 2) * 2 + (x - 1) % 2] // 4)
                    for y in range(height) for x in range(width))
    for kind in (1, 34892):
        check(f'mono-{kind}', mono, (33421, 33422, 50721, 50728, 50778),
              {262: [kind], 50713: [2, 2], 50714: levels, 50717: [4096],
               50829: [1, 1, 127, 255]}, (254, 126))

    # Both patterns start at (1, 1), with different repeat sizes. TIFF defaults to one uncompressed sample.
    levels = (0, 100, 200, 300, 400, 500)

    def sample(x, y):
        black = levels[(y % 2) * 3 + x % 3]
        gain = (.5, 1., .65)[cfa[(y % 6) * 6 + x % 6]]
        return struct.pack('<H', round(black + (4095 - black) * gain * .25))

    mosaic = b''.join(sample(x - 1, y - 1) for y in range(height) for x in range(width))
    check('xtrans', mosaic, (259, 277), {50829: [1, 1, 127, 255], 50713: [2, 3], 50714: levels}, (240, 112))
    check('mosaic-crop', mosaic, (), {50829: [1, 1, 127, 255], 50713: [2, 3], 50714: levels,
                                       50719: [42, 15], 50720: [160, 96]}, (160, 96))
    # Black levels can repeat independently of Bayer sites. The last sample
    # on each axis is active even though the stored sensor dimensions are odd.
    levels = [96 * (i + 1) for i in range(16)]
    dark = b''.join(struct.pack('<H', levels[((y - 1) % 4) * 4 + (x - 1) % 4])
                    for y in range(49) for x in range(65))
    for model, cfa in CFAS:
        fixtures.neutral_dng(source, model=model, cfa=cfa)
        tags = worker.tiff_tags(source)
        header = source.read_bytes()[:tags[273][2]]
        check(f'odd-{model}', dark, (), {256: [65], 257: [49], 278: [49], 50829: [1, 1, 49, 65],
                                         50719: [0, 0], 50720: [64, 48],
                                         50713: [4, 4], 50714: levels}, (64, 48), expected=0.)
    # A crop touching all four active edges must never interpolate masked sites.
    for (model, cfa), margin in zip(CFAS, (8, 7)):
        fixtures.neutral_dng(source, model=f'{model} masked', cfa=cfa, width=width, height=height)
        tags = worker.tiff_tags(source)
        header = source.read_bytes()[:tags[273][2]]
        period = math.isqrt(len(cfa))
        w, h = width - 2 * margin, height - 2 * margin
        masked = b''.join(struct.pack('<H', round(4095 * .25 * (.5, 1., .65)[cfa[(y % period)*period + x % period]]))
                          if 0 <= x < w and 0 <= y < h else bytes(2)
                          for y in range(-margin, h + margin) for x in range(-margin, w + margin))
        check(f'masked-{period}', masked, (), {50829: [margin, margin, h + margin, w + margin],
                                               50719: [0, 0], 50720: [w, h]}, (w, h))
    print('DNG float white level, RGB crop, monochrome, X-Trans and black-level offsets, and TIFF defaults match.')


def check_texture(binary, directory):
    # Three square charts: four-pixel oblique lines, a zone plate and real color edges.
    # Match the channel sensitivities of the generated DNG, including as-shot WB.
    width, height = 720, 240
    for model, cfa in CFAS:
        source = directory / f'detail-{model}.dng'
        period = math.isqrt(len(cfa))

        def sample(x, y):
            color = cfa[(y % period) * period + x % period]
            if x < height:
                value = .35 + .25 * math.sin((x - .45 * y) * math.pi / 2)
            elif x < 2 * height:
                radius_sq = (x - 1.5 * height)**2 + (y - .5 * height)**2
                value = .35 + .25 * math.sin(radius_sq * .01)
            else:
                value = (.12, .25, .65)[color if x % 32 < 16 else 2 - color]
            return round(4095 * (.5, 1., .65)[color] * value)

        samples = (sample(x, y) for y in range(height) for x in range(width))
        fixtures.neutral_dng(source, model=f'{model} detail', cfa=cfa, width=width, height=height, samples=samples)
        with resident.worker(binary) as process:
            info, pixels = render(process, source, 0, {})
            for bound in (128, 1600):
                initial = render(process, source, bound, {})
                assert render(process, source, bound, {}, camera_saturation=1.75) != initial
                assert render(process, source, bound, {}) == initial, ('stale saturation', model, bound)
        w, h = info['width'], info['height']
        origin = (width - w) // 2
        lines = zones = contrast = color = count = 0
        for y in range(6, h - 6):
            for x in range(6, height - 2 * origin - 6):
                i = 4 * (y * w + x)
                line = pixels[i:i+3]
                lines += max(line) - min(line)
                contrast += abs(line[1] - pixels[i+9])
                j = i + 4 * height
                zone = pixels[j:j+3]
                zones += max(zone) - min(zone)
                k = j + 4 * height
                color += (pixels[k+2] - pixels[k]) * (1 if (origin + x + 2 * height) % 32 < 16 else -1)
                count += 1
        errors = (lines / count, zones / count, contrast / count, color / count)
        assert lines < 4 * count and zones < 4 * count, (model, errors)
        assert contrast > 55 * count and color > 75 * count, (model, errors)
        print(f'{model} mean RGB spread on oblique lines and zone plate: {errors[0]:.2f}, {errors[1]:.2f}.')

        # Exact 2x, fractional 2.4x and 3x projections, including the cached overview.
        def texture(x, y):
            c = cfa[(y % period) * period + x % period]
            if y < 96 + origin:
                v = .35 + .25 * math.sin((x - .45 * y) * math.pi / 2)
                if x >= 384 + origin:
                    v += (.04, 0., -.04)[c]
            else:
                v = .1 if x < 384 + origin else .6
            return round(4095 * (.5, 1., .65)[c] * v)

        sw, sh = 768 + 2 * origin, 192 + 2 * origin
        chart = [texture(x, y) for y in range(sh) for x in range(sw)]

        def project(bound, name, wb):
            path = directory / f'{model}-{name}.dng'
            fixtures.neutral_dng(path, model=f'{model} chart', cfa=cfa, width=sw, height=sh,
                                 samples=chart, neutral=wb)
            output = path.with_suffix(f'.{bound}.tif')
            info = worker.run(binary, '--develop-base', path, output, bound)
            frame = worker.float_cache_samples(output)
            assert all(a == 1 for a in frame[3::4]), (model, bound)
            return info, frame

        for bound in (384, 320, 256):
            info, frame = project(bound, 'chart', (.5, 1., .65))
            assert (info['width'], info['height']) == (bound, bound // 4)
            spread = detail = tint = count = 0
            step = 0
            for y in range(5, bound // 8 - 5):
                for x in range(5, bound // 2 - 5):
                    i = 4 * (y * bound + x)
                    rgb = frame[i:i+3]
                    spread += max(rgb) - min(rgb)
                    detail += abs(rgb[1] - .35)
                    tint += frame[i+bound*2] - frame[i+bound*2+2]
                    count += 1
                for x in range(bound // 2 - 4, bound // 2 + 4):
                    i = 4 * ((y + bound // 8) * bound + x)
                    rgb = frame[i:i+3]
                    step = max(step, max(rgb) - min(rgb))
            stats = spread / count, detail / count, tint / count, step
            assert stats[0] < .01 and stats[1] > .015 and abs(stats[2] - .08) < .005 and step < .005, (model, bound, stats)
            print(f'{model} {bound}px linear RGB spread {stats[0]:.5f}, step {step:.5f}, tint {stats[2]:.5f}.')

        # Missing as-shot WB must behave like the same estimate recorded in the file.
        for bound in (384, 0):
            info, estimated = project(bound, 'auto', None)
            wb = info['raw']['neutral']
            assert .4 < wb[0] < .6 and .5 < wb[2] < .75, wb
            _, recorded = project(bound, 'recorded', wb)
            error = max(abs(a - b) for a, b in zip(estimated, recorded))
            assert error < .00005, (model, bound, wb, error)


def check_regions(binary, directory):
    width, height = 1552, 584
    data = random.Random(0).randbytes(width * height * 2)
    for model, cfa in CFAS:
        source = directory / f'portrait-{model}.dng'
        samples = (135 + ((v >> 4) & 255) for v, in struct.iter_unpack('<H', data))
        fixtures.neutral_dng(source, model=model, cfa=cfa, width=width, height=height, samples=samples, orientation=6)
        with resident.worker(binary) as reference, resident.worker(binary) as partial:
            for settings in [{}, {'raw_temperature': 4800}, {'raw_temperature': 4800, 'noise_luma': 15},
                             {'sharpen': 50, 'ca_red': 7, 'defringe': True}]:
                info, full = render(reference, source, 0, settings)
                fw, fh = info['width'], info['height']
                assert fw < fh
                for x, y, w, h in [(127, 313, 3, 155), (0, 1155, 54, 55), (113, 131, 155, 121),
                                   (114, 130, 155, 121), (fw-33, fh-47, 33, 47), (0, 0, 17, 137),
                                   (9, 650, fw-9, 222)]:
                    expected = b''.join(full[(row*fw+x)*4:(row*fw+x+w)*4] for row in range(y, y+h))
                    view, pixels = render(partial, source, 0, settings, region=[x, y, w, h])
                    assert (view['width'], view['height']) == (w, h)
                    assert pixels == expected, (model, settings, x, y, w, h)
                for bound in (384, 1600, 0):
                    assert render(partial, source, bound, settings) == render(reference, source, bound, settings)
        print(f'{model} portrait tiles, pans, detail, WB and return to Fit match independent full frames.')


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('binary', type=Path)
    parser.add_argument('--packaged', action='store_true', help='Require the bundled Canon EOS M50 DCP')
    args = parser.parse_args()
    binary = args.binary.resolve()
    with tempfile.TemporaryDirectory(prefix='raw-contract-') as temporary:
        directory = Path(temporary) / '日本語 photos'
        directory.mkdir()
        if args.packaged:
            check_packaged_profile(binary, directory)
        os.environ['OPENROOM_CAMERA_PROFILES'] = str(directory)
        check_replaced_source(binary, directory)
        check_profile(binary, directory)
        check_lenses(binary, directory)
        check_decode_errors(binary, directory)
        check_dng_defaults(binary, directory)
        check_texture(binary, directory)
        check_regions(binary, directory)


if __name__ == '__main__':
    main()
