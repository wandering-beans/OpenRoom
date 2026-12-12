#!/usr/bin/env python3
"""Opt-in 102 MP RAW edit, 1:1 pixel comparison and 16-bit TIFF round trip."""
from importlib import import_module
import json
from pathlib import Path
import sys
import tempfile

fixture = import_module('test-highlight-recovery')
resident = import_module('test-preview-equivalence')
worker = import_module('test-develop-worker')


def check_tile(full, width, rect, tile):
    x, y, w, h = rect
    assert len(tile) == w * h * 4
    for row in range(h):
        offset = ((row + y) * width + x) * 4
        assert tile[row*w*4:(row+1)*w*4] == full[offset:offset+w*4], row


def check_sensor_rotation(binary, root):
    # Neither dimension is divisible by the strip height. Vary both axes so that
    # reversing just the last strip or dropping its final rows is visible.
    def render(orientation):
        path = root / f'orientation-{orientation}.dng'
        fixture.neutral_dng(path, width=546, height=398, orientation=orientation, stagger=True)
        info, rgba = resident.render(process, path, 0, {})
        width = info['width']
        pixels = memoryview(rgba).cast('I')
        return [tuple(pixels[i:i + width]) for i in range(0, len(pixels), width)]

    with resident.worker(binary) as process:
        rows = render(1)
        assert render(6) == list(zip(*rows[::-1]))
        assert render(8) == list(zip(*rows))[::-1]


def check_all_tiles(binary, source):
    # On a small RAW the tiles intersecting the viewport can cover the entire photo.
    # Its histogram still needs the averaged full-resolution denoise, once only.
    fixture.neutral_dng(source, width=1032, height=1184)
    settings = {'noise_luma': 11, 'noise_color': 18, 'ca_blue': -4}

    def overview(region):
        with resident.worker(binary) as process:
            resident.render(process, source, 1600, {})
            resident.render(process, source, 0, settings, region=region)
            info, pixels = resident.render(process, source, 384, settings, shared_draft=True)
            return info['histogram'], pixels

    assert overview([454, 549, 113, 79]) == overview(None)


def check_sharpen_after_denoise(binary, source):
    # A zoom drag uses a smaller projection between the denoise and the final sharpen.
    fixture.neutral_dng(source, width=2208, height=1664, stagger=True)
    region = [451, 351, 619, 457]
    noise = dict(noise_luma=16, noise_color=21, ca_red=3)
    sharp = dict(noise, sharpen=49, sharpen_masking=17)

    def settle(process, edit):
        info, tile = resident.render(process, source, 0, edit, region=region)
        hist, preview = resident.render(process, source, 384, edit, shared_draft=True)
        return tile, info['histogram'], preview, hist['histogram']

    with resident.worker(binary) as process:
        resident.render(process, source, 1600, {})
        original = settle(process, noise)
        for edit in (sharp, dict(sharp, exposure=-.5), noise, sharp,
                     dict(sharp, noise_luma=25), dict(sharp, raw_temperature=4000)):
            resident.render(process, source, 384, edit, region=region, shared_draft=True)
            actual = settle(process, edit)
            if edit == noise:
                assert actual == original
                continue
            with resident.worker(binary) as fresh:
                resident.render(fresh, source, 1600, {})
                assert actual == settle(fresh, edit), edit


def main():
    binary = Path(sys.argv[1]).resolve()
    with tempfile.TemporaryDirectory(prefix='large-raw-') as temp:
        root = Path(temp)
        check_sensor_rotation(binary, root)
        check_all_tiles(binary, root / 'all-tiles.dng')
        check_sharpen_after_denoise(binary, root / 'sharpen.dng')
        source = root / 'large.dng'
        fixture.neutral_dng(source, width=11648, height=8736)
        original = worker.digest(source)
        recipe = {'raw_temperature': 5250, 'raw_tint': 4, 'exposure': .25,
                  'highlights': -22, 'shadows': 16, 'contrast': 8}
        rect = [997, 1953, 1471, 990]
        with resident.worker(binary) as process:
            fit, before = resident.render(process, source, 1920, {})
            assert fit['width'] == 1920
            gain = {'exposure': -.75}
            _, overview = resident.render(process, source, 384, gain, shared_draft=True)
            _, first = resident.render(process, source, 0, {}, region=rect)
            # Alternate between the zoomed drag and the whole-photo histogram.
            # The latter must not accidentally use the sensor tile as its source.
            resident.render(process, source, 384, gain, region=rect, shared_draft=True)
            resident.render(process, source, 0, gain, region=rect)
            _, repeated = resident.render(process, source, 384, gain, shared_draft=True)
            assert repeated == overview
            draft, _ = resident.render(process, source, 384, recipe, region=rect, shared_draft=True)
            assert max(draft['width'], draft['height']) <= 384
            info, edited = resident.render(process, source, 0, recipe, region=rect)
            assert [info['width'], info['height']] == rect[2:] and edited != first
            # A 4K display at 50% needs more than 12 MP of original pixels.
            wide = [2189, 1507, 6107, 3463]
            _, wide_tile = resident.render(process, source, 0, recipe, region=wide)
            _, after = resident.render(process, source, 1920, recipe)
            assert before != after
            info, full = resident.render(process, source, 0, recipe)
            width, height = info['width'], info['height']
            assert width * height > 100_000_000
            check_tile(full, width, rect, edited)
            check_tile(full, width, wide, wide_tile)
            del full, wide_tile
            # A diagonal pan projects two narrow strips. Each needs the same
            # denoise overlap as the full frame, including at the sensor edge.
            noise = dict(recipe, noise_luma=16, noise_color=21)
            corner = [width - rect[2], height - rect[3], *rect[2:]]
            moved = [corner[0] - 131, corner[1] - 97, *rect[2:]]
            resident.render(process, source, 1920, noise)
            _, tile = resident.render(process, source, 0, noise, region=corner)
            resident.render(process, source, 384, noise, shared_draft=True)
            _, pan = resident.render(process, source, 0, noise, region=moved)
            _, full = resident.render(process, source, 0, noise)
            check_tile(full, width, corner, tile)
            check_tile(full, width, moved, pan)
            del full, tile, pan
            # Leave the 100 MP projection, then exercise the cropped path from scratch.
            resident.render(process, source, 1920, recipe)
            crop = dict(recipe, quarter_turns=1, flip_h=True, crop=[.25,.25,.375,.375],
                        angle=3.15, distortion=8, grain=25, texture=12, vignette=-35,
                        repairs=[dict(mode='heal', target=[.31,.32], source=[.27,.31],
                                      radius=.052, feather=.4, opacity=.9)],
                        masks=[dict(name='Test', enabled=True, invert=False, amount=.7,
                                    adjustments=dict(exposure=.4, clarity=32),
                                    shapes=[dict(kind='linear', operation='add', start=[.2,.25],
                                                 end=[.8,.7], radius=.1, feather=.5, opacity=.9,
                                                 points=[], color=[.5,.5,.5], range=[.1,.8])])])
            local = [301, 402, 471, 391]
            absolute = [height // 4 + local[0], width // 4 + local[1], *local[2:]]
            _, tile = resident.render(process, source, 0, crop, region=absolute)
            frame, cropped = resident.render(process, source, 0, crop)
            assert (frame['width'], frame['height']) == (height * 3 // 8, width * 3 // 8)
            check_tile(cropped, frame['width'], local, tile)
            _, reused = resident.render(process, source, 0, crop, region=absolute)
            assert reused == tile
            _, changed = resident.render(process, source, 0, dict(crop, raw_temperature=3850), region=absolute)
            assert changed != tile
            _, restored = resident.render(process, source, 0, crop, region=absolute)
            assert restored == tile
            # The sharpness cache changes scale and support at both sensor edges.
            # Returning to the original view must produce the same pixels, including
            # after a reduced drag, a masking edit and a whole-photo histogram.
            sharp = dict(recipe, sharpen=48, sharpen_masking=19, sharpen_detail=67)
            left = [0, height - 701, 1133, 701]
            right = [width - 903, 0, 903, 791]
            _, reference = resident.render(process, source, 0, sharp, region=left)
            for area in [left, right]:
                for amount in [57, 64]:
                    edit = dict(sharp, sharpen=amount)
                    draft, _ = resident.render(process, source, 384, edit, region=area, shared_draft=True)
                    assert max(draft['width'], draft['height']) <= 384
                resident.render(process, source, 0, edit, region=area)
                resident.render(process, source, 384, edit, shared_draft=True)
            resident.render(process, source, 0, dict(sharp, sharpen_masking=40), region=left)
            _, restored = resident.render(process, source, 0, sharp, region=left)
            assert restored == reference
            _, full = resident.render(process, source, 0, sharp)
            check_tile(full, width, left, reference)
            del full
        settings = root / 'recipe.json'
        settings.write_text(json.dumps(recipe))
        exported = root / 'output.tif'
        worker.run(binary, '--develop-export', source, exported, settings, 'tiff')
        tags = worker.tiff_tags(exported)
        assert (tags[256][2], tags[257][2]) == (width, height)
        with exported.open('rb') as stream:
            order = 'little' if stream.read(2) == b'II' else 'big'
            stream.seek(tags[258][2])
            assert all(int.from_bytes(stream.read(2), order) == 16 for _ in range(tags[258][1]))
        base = worker.run(binary, '--develop-base', exported, root / 'fit.tif', 1920)
        assert (base['source_width'], base['source_height']) == (width, height)
        assert worker.digest(source) == original
        print(f'{width} × {height}: edited, denoised and sharpened tiles match full pixels, 16-bit TIFF reopens, RAW unchanged')


if __name__ == '__main__':
    main()
