#!/usr/bin/env python3
"""Check DCP exposure ownership and RAW detail scale through the shipped C ABI."""
from contextlib import contextmanager
import array
import ctypes as c
from importlib import import_module
import json
import math
import os
from pathlib import Path
import random
import struct
import subprocess
import sys
import tempfile


class Adjustments(c.Structure):
    _fields_ = [(name, c.c_float) for name in (
        'exposure', 'temperature', 'tint', 'raw_temperature', 'raw_tint',
        'sharpen', 'sharpen_radius', 'sharpen_detail', 'sharpen_masking',
        'noise_luma', 'noise_color', 'scale')] + [
        ('ca_auto', c.c_uint32), ('defringe', c.c_uint32)] + [
        (name, c.c_float) for name in ('ca_red', 'ca_blue', 'defringe_radius', 'defringe_threshold')] + [('lens_profile', c.c_uint32), ('lens_model', c.c_char * 256)]


class Frame(c.Structure):
    _fields_ = [(name, c.c_uint32) for name in
                ('width', 'height', 'source_width', 'source_height')] + [
        ('temperature', c.c_double), ('green', c.c_double)]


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


def load_engine(library):
    dll_directory = os.add_dll_directory(str(library.resolve().parent)) if os.name == "nt" else None
    engine = c.CDLL(str(library.resolve()))
    signatures = {
        'init': ([c.c_char_p, c.c_char_p], c.c_int),
        'open': ([c.c_char_p, c.POINTER(c.c_float), c.c_uint32, c.c_uint32, c.c_uint32], c.c_void_p),
        'reopen': ([c.c_void_p, c.c_uint32], c.c_void_p),
        'render': ([c.c_void_p, c.POINTER(Adjustments), c.POINTER(Frame)], c.c_int),
        'render_view': ([c.c_void_p, c.POINTER(Adjustments), c.c_uint32, c.POINTER(c.c_uint32), c.POINTER(Frame)], c.c_int),
        'copy': ([c.c_void_p, c.POINTER(c.c_float), c.c_size_t], c.c_int),
        'copy_view': ([c.c_void_p, c.POINTER(c.c_float), c.c_size_t, c.c_uint32, c.c_uint32], c.c_int),
        'close': ([c.c_void_p], None),
        'camera': ([c.c_void_p], c.c_char_p),
        'lens_candidate': ([c.c_void_p, c.c_size_t, c.POINTER(c.c_uint32)], c.c_char_p),
        'auto_ca_supported': ([c.c_void_p], c.c_int),
        'error': ([], c.c_char_p),
    }
    for name, (args, result) in signatures.items():
        function = getattr(engine, 'openroom_rt_' + name)
        function.argtypes, function.restype = args, result
    engine.dll_directory = dll_directory
    return engine


def measure(library, offset):
    engine = load_engine(library)
    with tempfile.TemporaryDirectory(prefix='rtengine-contract-') as temporary:
        directory = Path(temporary) / '日本語 photos'
        directory.mkdir()
        profiles = directory / 'dcpprofiles'
        profiles.mkdir()
        source = directory / 'neutral.dng'
        import_module('test-highlight-recovery').neutral_dng(source)
        assert engine.openroom_rt_init(str(directory).encode('utf-8'), str(directory).encode('utf-8')) == 0, engine.openroom_rt_error()
        session = engine.openroom_rt_open(str(source).encode('utf-8'), None, 0, 0, 128)
        assert session, engine.openroom_rt_error()
        try:
            dimensions = engine.openroom_rt_source_size
            dimensions.argtypes = [c.c_void_p, c.POINTER(c.c_uint32), c.POINTER(c.c_uint32)]
            dimensions.restype = None
            width, height = c.c_uint32(), c.c_uint32()
            dimensions(session, c.byref(width), c.byref(height))
            assert width.value > 128 and height.value > 0
            camera = engine.openroom_rt_camera(session).decode()
            assert 'Synthetic Bayer' in camera, ('lost camera metadata on Unicode path', camera)
            profile(profiles / (camera + '.dcp'), offset)
            settings = Adjustments(sharpen_radius=3, sharpen_detail=25, scale=1, defringe_radius=2, defringe_threshold=13)
            def render(handle=session):
                frame = Frame()
                assert engine.openroom_rt_render(handle, c.byref(settings), c.byref(frame)) == 0, engine.openroom_rt_error()
                assert (frame.source_width, frame.source_height) == (width.value, height.value)
                pixels = (c.c_float * (frame.width * frame.height * 4))()
                c.memset(pixels, 0xff, c.sizeof(pixels))
                assert engine.openroom_rt_copy(handle, pixels, len(pixels) - 1) != 0
                assert math.isnan(pixels[0]), 'a size mismatch must not start a partial copy'
                assert engine.openroom_rt_copy(handle, pixels, len(pixels)) == 0
                result = list(pixels)
                assert all(map(math.isfinite, result)), 'the Rust buffer requires every sample to be initialized'
                return result
            original = render()
            frame = Frame()
            assert engine.openroom_rt_render(session, c.byref(settings), c.byref(frame)) == 0
            w, h = (frame.width + 1) // 2, (frame.height + 1) // 2
            count = w * h * 4
            resized = (c.c_float * (frame.width * h * 4 + 1))()
            c.memset(resized, 0xff, c.sizeof(resized))
            for dw, dh, size in [(w, h, count - 1), (0, h, 0), (w, 0, 0), (1, 1, 4),
                                 (frame.width, h, frame.width * h * 4)]:
                assert engine.openroom_rt_copy_view(session, resized, size, dw, dh) != 0
                assert math.isnan(resized[0]), 'invalid resize wrote to the destination'
            assert engine.openroom_rt_copy_view(session, resized, count, w, h) == 0
            assert math.isnan(resized[count]) and all(map(math.isfinite, resized[:count]))
            assert all(a == 1. for a in resized[3:count:4])
            assert original == render(), 'Repeated rendering applied the profile twice'
            assert engine.openroom_rt_auto_ca_supported(session) == 1
            settings.ca_auto = 1
            corrected = render()
            assert corrected == render(), 'Automatic CA correction must not accumulate'
            settings.ca_auto = 0
            assert original == render(), 'Disabling automatic CA must restore the original RAW'
            @contextmanager
            def preview(bound, parent=None):
                handle = (engine.openroom_rt_open(str(source).encode('utf-8'), None, 0, 0, bound)
                          if parent is None else engine.openroom_rt_reopen(parent, bound))
                assert handle, engine.openroom_rt_error()
                try:
                    yield handle
                finally:
                    engine.openroom_rt_close(handle)

            width_px, height_px = 1552, 584
            # Low-light texture at a shortened AMaZE tile exposes interpolation
            # buffers inherited from another tile on the same worker thread.
            data = random.Random(0).randbytes(width_px * height_px * 2)
            samples = array.array('H', (135 + ((v >> 4) & 255) for v, in struct.iter_unpack('<H', data)))
            if sys.byteorder != 'little':
                samples.byteswap()

            def view(handle, bound, rect=None):
                frame = Frame()
                area = (c.c_uint32 * 4)(*rect) if rect else None
                assert not engine.openroom_rt_render_view(handle, c.byref(settings), bound, area, c.byref(frame)), engine.openroom_rt_error()
                pixels = (c.c_float * (frame.width * frame.height * 4))()
                assert not engine.openroom_rt_copy(handle, pixels, len(pixels))
                return frame.width, frame.height, bytes(pixels)

            # Keep the sensor grid fixed across rotation, pans, WB changes
            # and the return to Fit, including partial tiles at both edges.
            xtrans = tuple(map(int, '110112112110201021112110110112021201'))
            for model, cfa in [('Synthetic Bayer', (0, 1, 1, 2)), ('X-Trans', xtrans)]:
                tiled = directory / f'portrait-{model}.dng'
                import_module('test-highlight-recovery').neutral_dng(
                    tiled, model=model, cfa=cfa, width=width_px, height=height_px, orientation=6)
                with tiled.open('r+b') as stream:
                    stream.seek(-len(data), 2)
                    samples.tofile(stream)

                reference, partial = [engine.openroom_rt_open(str(tiled).encode('utf-8'), None, 0, 0, 0) for _ in range(2)]
                try:
                    assert reference and partial, engine.openroom_rt_error()
                    for temperature, luma in [(0, 0), (4800, 0), (4800, 15)]:
                        settings.raw_temperature, settings.noise_luma = temperature, luma
                        fw, fh, full = view(reference, 0)
                        # Three columns force scalar color conversion on a fresh area.
                        for x, y, w, h in [(127, 313, 3, 155), (0, 1155, 54, 55), (113, 131, 155, 121), (114, 130, 155, 121),
                                           (fw-33, fh-47, 33, 47), (0, 0, 17, 137), (9, 650, fw-9, 222)]:
                            expected = b''.join(full[(row*fw+x)*16:(row*fw+x+w)*16] for row in range(y,y+h))
                            assert view(partial, 0, (x, y, w, h)) == (w, h, expected), (temperature, luma, x, y)
                    assert view(partial, 192) == view(reference, 192)
                    assert view(partial, 0) == view(reference, 0)
                finally:
                    settings.raw_temperature, settings.noise_luma = 0, 0
                    engine.openroom_rt_close(reference)
                    engine.openroom_rt_close(partial)

            # Opening a draft must not switch a pending full-quality session to FAST.
            with preview(128) as pending, preview(384) as draft:
                assert render(pending) == original, 'Another session changed the demosaic quality'
                for draft_ca, display_ca in [(0, 0), (1, 0), (0, 1)]:
                    settings.ca_auto = draft_ca
                    render(draft)
                    with preview(128, draft) as display:
                        settings.ca_auto = display_ca
                        assert render(display) == (corrected if display_ca else original), 'Stale draft mosaic'
                        # Reopening shares the decoded sensor, not the current
                        # demosaic. Switching back must restore FAST and CA.
                        settings.ca_auto = draft_ca
                        settings.raw_temperature = 4600
                        with preview(384) as fresh:
                            assert render(draft) == render(fresh), 'Display replaced draft sensor data'
                        settings.raw_temperature = 0
                        settings.ca_auto = display_ca
                        assert render(display) == (corrected if display_ca else original)
            settings.ca_auto = 0
            # Several sensor pixels per preview pixel, including clipped highlights.
            bound = 64
            with preview(bound) as small:
                as_shot = render(small)
                for temperature, tint, ca in [(4300, 0, 0), (6800, 0, 0), (6800, 20, 0),
                                             (5200, 20, 1), (4200, -15, 1), (5900, 12, 1)]:
                    settings.raw_temperature, settings.raw_tint, settings.ca_auto = temperature, tint, ca
                    edited = render(small)
                    with preview(bound) as fresh:
                        assert edited != as_shot and edited == render(fresh), ('stale RAW preview', temperature, tint, ca)
                settings.raw_temperature, settings.raw_tint, settings.ca_auto = 0, 0, 0
                assert render(small) == as_shot, 'Resetting WB and sensor corrections must restore the original pixels'
            settings.exposure = -1
            exposed = render()
            assert all(abs(exposed[i] * 2 - original[i]) < 1e-5 for i in range(len(original)) if i % 4 != 3)
            settings.exposure, settings.sharpen = 0, 100
            detailed = render()
            settings.scale = .3
            rescaled = render()
            scale_error = max(abs(a - b) for a, b in zip(detailed, rescaled))
            return {'camera': camera, 'samples': original[::16], 'detail_scale_error': scale_error}
        finally:
            engine.openroom_rt_close(session)


def lens_generations(library):
    engine = load_engine(library)
    data = Path(__file__).resolve().parents[1] / '.tools/rtengine/data'
    with tempfile.TemporaryDirectory() as temp:
        assert engine.openroom_rt_init(str(data).encode(), temp.encode()) == 0
        for i, generation in enumerate(('', ' II')):
            path = Path(temp) / f'canon-{i}.dng'
            import_module('test-highlight-recovery').neutral_dng(
                path, 'Canon', 'Canon EOS 5DS R', f'EF24-105mm f/4L IS{generation} USM')
            session = engine.openroom_rt_open(str(path).encode(), None, 0, 0, 384)
            assert session
            try:
                profiles = []
                flags = c.c_uint32()
                while (name := engine.openroom_rt_lens_candidate(session, len(profiles), c.byref(flags))):
                    profiles.append((name.decode(), flags.value))
                auto = [n for n, flags in profiles if len(profiles) == 1 or flags & 8]
                assert auto == [f'Canon Canon EF 24-105mm f/4L IS{generation} USM'], (generation, profiles)
            finally:
                engine.openroom_rt_close(session)


def main():
    library = Path(sys.argv[1])
    if len(sys.argv) == 3:
        print(json.dumps(measure(library, int(sys.argv[2]))))
        return
    samples = [json.loads(subprocess.check_output(
        [sys.executable, __file__, str(library), str(offset)], text=True, timeout=120)) for offset in (0, 1)]
    error = max(abs(b - a * 2) for a, b in zip(samples[0]['samples'], samples[1]['samples']))
    assert error < 1e-5, ('DCP +1 EV must apply exactly once', error)
    assert all(result['detail_scale_error'] == 0 for result in samples), 'RAW sharpening used the requested output scale instead of its processing dimensions'
    lens_generations(library)
    print(json.dumps({'lens_generations': 'passed', 'dcp_gain_error': error, 'detail_scale_error': 0, 'repeated_exposure': 'passed'}))


if __name__ == '__main__':
    main()
