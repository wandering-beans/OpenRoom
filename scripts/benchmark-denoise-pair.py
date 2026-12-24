#!/usr/bin/env python3
"""Compare two real RAW exposures of the same scene in linear camera RGB.

Usage: python3 scripts/benchmark-denoise-pair.py OPENROOM LOW_ISO HIGH_ISO
Requires Python 3.11+, numpy, opencv-python-headless, rawpy.
--delta-e also requires tifffile and scikit-image. No downloads.
"""
import argparse
import hashlib
from importlib import import_module
import json
from pathlib import Path
import shutil
import tempfile

import cv2
import numpy as np
import rawpy


def digest(path):
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def run(binary, photo, folder, method, strength, before=None):
    folder.mkdir()
    if before is not None:
        shutil.copyfile(before, folder / 'before.png')
    settings = dict(version=1, noise_luma=0, noise_color=0, sharpen=0)
    (folder / 'settings.json').write_text(json.dumps(settings))
    call = import_module('benchmark-analytic-denoise').call
    info, info_ms = call(
        binary, '--ai-denoise-session', photo, folder, method, str(strength), timings=folder,
    )
    info['wall_ms'] = info_ms
    expected = 'none' if not strength else 'analytic' if method == 'analytic' else None
    provider = info['provider']
    if (expected and provider != expected) or (not expected and not info.get('tiles')):
        raise ValueError(f'Unexpected {provider} result for {method} at {strength}%')
    if strength:
        stages = ('denoise-analytic', 'denoise-demosaic', 'denoise-color') if method == 'analytic' else ('denoise-ai',)
        info['filter_ms'] = sum(info['stage_ms'].get(stage, 0) for stage in stages)
    return info


def run_trials(methods, high, root, repeat, analytic_first, before=None):
    # Keep just the first set of files for scoring. A new session on every
    # trial prevents the strength-slider cache from bypassing computation.
    trials = {key: [] for key in methods}
    outputs = {}
    for i in range(repeat):
        order = list(methods)
        if bool(i % 2) != analytic_first:
            order.reverse()
        for key in order:
            worker, method = methods[key]
            with tempfile.TemporaryDirectory(dir=root) as scratch:
                folder = (Path(scratch) if i else root) / key
                record = run(worker, high, folder, method, 100, before)
                pixels = folder / ('analytic.u16' if method == 'analytic' else 'inference.u16')
                record['rgb_sha256'] = digest(pixels)
                if i and record['rgb_sha256'] != trials[key][0]['rgb_sha256']:
                    raise ValueError(f'{key} changed output between trials')
                trials[key].append(record)
                if not i:
                    outputs[key] = pixels
    return trials, outputs


def original(folder):
    with rawpy.imread(str(folder / 'result.dng')) as raw:
        pixels = raw.raw_image_visible
        if pixels.ndim != 3 or pixels.shape[2] < 3 or pixels.dtype != np.uint16:
            raise ValueError('Expected a 16-bit linear RGB DNG')
        return pixels[:, :, :3].copy()


def smooth(a, sigma):
    return cv2.GaussianBlur(a, (0, 0), sigma)


def overall_motion(source, reference):
    """Seed local registration when handheld exposures also differ in rotation."""
    h, w = source.shape[:2]

    def small(a):
        tiny = cv2.resize(a, (w // 8, h // 8), interpolation=cv2.INTER_AREA)
        return np.log(.01 + tiny.mean(2, dtype='f') / 65535)

    a, b = small(source), small(reference)
    matrix = np.eye(2, 3, dtype='f')
    for mode in (cv2.MOTION_TRANSLATION, cv2.MOTION_AFFINE):
        _, matrix = cv2.findTransformECC(a, b, matrix, mode, (3, 50, 1e-5))
    matrix[:, 2] *= 8
    return matrix


def warp(image, matrix):
    return cv2.warpAffine(
        image, matrix, image.shape[:2][::-1],
        flags=cv2.INTER_CUBIC | cv2.WARP_INVERSE_MAP, borderMode=cv2.BORDER_REFLECT,
    )


def register(source, reference, matrix, affine):
    # All decisions here depend exclusively on the two untreated exposures.
    def half(a):
        return cv2.resize(a, (256, 256), interpolation=cv2.INTER_AREA)

    def light(a):
        return np.log1p(30 * smooth(a.mean(2), 1.2).clip(0))

    a, b = half(source), half(reference)
    mode = cv2.MOTION_AFFINE if affine else cv2.MOTION_TRANSLATION
    stop = (3, 35, .0001) if affine else (3, 30, .002)
    try:
        corr, matrix = cv2.findTransformECC(light(a), light(b), matrix, mode, stop, None, 5 if affine else 3)
    except cv2.error:
        return None
    if not np.isfinite(corr) or corr < .8 or np.max(abs(matrix[:, :2] - np.eye(2))) > .035:
        return None
    if not affine and np.max(abs(matrix[:, 2])) > 4:
        return None

    # Correct exposure per channel in midtones. Ignore moving subjects,
    # flickering lights, clipping and areas with no reliable shadow signal.
    b = warp(b, matrix)
    x, y = smooth(a, 2)[12:-12, 12:-12], smooth(b, 2)[12:-12, 12:-12]
    mid = (y > .012) & (y < .83) & (x < .84)
    if not mid.any(axis=(0, 1)).all():
        return None
    gain = np.nanmedian(np.where(mid, x / y.clip(.001), np.nan), axis=(0, 1))
    if not ((gain > .66) & (gain < 1.62)).all():
        return None
    b *= gain
    mask = (b.min(2) > .0015) & (b.max(2) < .91) & (a.max(2) < 1)
    mask &= abs(smooth(a - b, 3)).max(2) < .007 + .1 * smooth(b, 3).max(2)
    mask[:10] = mask[-10:] = False
    mask[:, :10] = mask[:, -10:] = False
    if mask.mean() < .30:
        return None
    # Pixel centers of the half-resolution image are offset by half a pixel.
    matrix[:, 2] = 2 * matrix[:, 2] + (.5 - matrix[:, :2] @ np.array([.5, .5], dtype='f'))
    target = np.clip(warp(reference, matrix) * gain, 0, 1)
    return target, mask.repeat(2, axis=0).repeat(2, axis=1)


def measure(pixels, target, mask):
    error = pixels - target
    a, b = np.sqrt(pixels), np.sqrt(target)
    color = a - b
    color -= color.mean(2, keepdims=True)
    x, y = a.mean(2), b.mean(2)
    mx, my = smooth(x, 1.5), smooth(y, 1.5)
    vx, vy = smooth(x * x, 1.5) - mx * mx, smooth(y * y, 1.5) - my * my
    cov = smooth(x * y, 1.5) - mx * my
    ssim = ((2 * mx * my + .0001) * (2 * cov + .0009)
            / ((mx * mx + my * my + .0001) * (vx + vy + .0009)))
    return np.mean(error[mask] ** 2), np.mean(color[mask] ** 2), ssim[mask].mean()


def gradient(rgb):
    light = smooth(np.sqrt(rgb).mean(2), 1.0)
    dx = cv2.Sobel(light, -1, 1, 0, scale=1/8)
    dy = cv2.Sobel(light, -1, 0, 1, scale=1/8)
    return np.stack((dx, dy))


def psnr(mse):
    return round(float(-10 * np.log10(max(mse, 1e-30))), 4)


def d65_matrix(path):
    """Approximate D65 XYZ from the same high-ISO DNG profile for all images."""
    import tifffile

    with tifffile.TiffFile(path) as dng:
        tags = dng.pages[0].tags
        # Single-illuminant profiles (e.g. PENTAX KP) store D65 in slot 1.
        matrix_tag = next((m for m, light in ((50722, 50779), (50721, 50778))
                           if m in tags and light in tags and tags[light].value == 21), None)
        if matrix_tag is None or 50728 not in tags:
            raise ValueError('Expected a DNG with a D65 color matrix and AsShotNeutral')

        def rationals(tag):
            pairs = np.asarray(tags[tag].value, dtype='f').reshape(-1, 2)
            if not pairs[:, 1].all():
                raise ValueError(f'Zero denominator in DNG tag {tag}')
            return pairs[:, 0] / pairs[:, 1]

        matrix = rationals(matrix_tag).reshape(3, 3)
        neutral = rationals(50728).reshape(3)
    if not np.isfinite(neutral).all() or (neutral <= 0).any():
        raise ValueError('Invalid AsShotNeutral')
    white = np.array([.95047, 1, 1.08883], dtype='f')
    return np.linalg.inv(matrix) * ((matrix @ white) / neutral)


def compare(source, reference, outputs, affine=False, reference_ev=0, xyz=None):
    if xyz is not None:
        from skimage import color

        def lab(rgb):
            return color.xyz2lab(np.maximum(0, rgb @ xyz.T))

    if any(a.shape != source.shape for a in (reference, *outputs.values())):
        raise ValueError('Exposures must have the same dimensions')
    h, w = source.shape[:2]
    if min(h, w) < 632:
        raise ValueError('Use full-size RAW exposures')
    flow = overall_motion(source, reference) if affine else np.eye(2, 3, dtype='f')
    delta = flow[:, :2] - np.eye(2)
    photos = {'source': source, **outputs}
    scores = {name: [] for name in photos}
    counts, errors = {}, {}
    edge_power = 0.0
    projection = dict.fromkeys(photos, 0.0)
    gradient_error = dict.fromkeys(photos, 0.0)
    tested = pixels = 0

    def centers(size):
        return np.linspace(316, size - 316, 1 + (size - 512) // 640).astype(int)

    for y in centers(h):
        for x in centers(w):
            tested += 1
            offset = np.rint(delta @ [x, y] + flow[:, 2]).astype(int)
            u, v = x + offset[0], y + offset[1]
            if not (256 <= v < h - 256 and 256 <= u < w - 256):
                continue
            matrix = flow.copy()
            matrix[:, 2] = (delta @ [x - 256, y - 256] + flow[:, 2] - offset) / 2
            region = np.s_[y - 256:y + 256, x - 256:x + 256]
            low = reference[v - 256:v + 256, u - 256:u + 256].astype('f') / 65535
            pair = register(source[region].astype('f') / 65535, low * (2.0 ** reference_ev), matrix, affine)
            if pair is None:
                continue
            target, mask = pair
            pixels += int(mask.sum())
            # Use only the registered low-ISO exposure to select edges.
            ref = gradient(target)
            power = np.square(ref).sum(axis=0)
            edges = mask & (power > .02 ** 2)
            zones = {'shadows': mask & (target.mean(2) < .05), 'edges': edges}
            edge_power += power[edges].sum(dtype=np.float64)
            ref_edges = ref[:, edges]
            for zone, selected in zones.items():
                counts[zone] = counts.get(zone, 0) + int(selected.sum())
                errors.setdefault(zone, {name: 0.0 for name in photos})
            if xyz is not None:
                target_lab = lab(target[mask])
            for name, image in photos.items():
                rgb = image[region].astype('f') / 65535
                values = measure(rgb, target, mask)
                squared = np.square(rgb - target).mean(2)
                for zone, selected in zones.items():
                    errors[zone][name] += squared[selected].sum(dtype=np.float64)
                # A smooth result can improve RGB error but weaken contours.
                # Project onto the reference so extra noise isn't counted as detail.
                actual = gradient(rgb)[:, edges]
                projection[name] += (actual * ref_edges).sum(dtype=np.float64)
                gradient_error[name] += np.square(actual - ref_edges).sum(dtype=np.float64)
                if xyz is not None:
                    values += (color.deltaE_ciede2000(lab(rgb[mask]), target_lab).mean(),)
                scores[name].append(values)
    if not pixels:
        raise ValueError('No comparable regions. Check the subject, exposure and alignment.')
    summary = {}
    for name, values in scores.items():
        mse, chroma, ssim, *delta_e = np.mean(values, axis=0, dtype=np.float64)
        summary[name] = dict(psnr_db=psnr(mse), chroma_db=psnr(chroma), ssim=round(float(ssim), 6))
        if delta_e:
            summary[name]['delta_e00'] = round(float(delta_e[0]), 4)
    result = dict(tested=tested, accepted=len(scores['source']), pixels=pixels, scores=summary)
    result['zones'] = {
        zone: dict(pixels=n, psnr_db={name: psnr(err / n) for name, err in errors[zone].items()})
        for zone, n in counts.items() if n
    }
    if edge_power:
        result['edge_gradient'] = {
            name: dict(gain=round(float(projection[name] / edge_power), 6),
                       relative_rmse=round(float(np.sqrt(gradient_error[name] / edge_power)), 6))
            for name in photos
        }
    if 'auto' in scores and 'analytic' in scores:
        result['analytic_psnr_wins'] = sum(int(a[0] < b[0]) for a, b in zip(scores['analytic'], scores['auto']))
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binary', type=Path)
    parser.add_argument('low_iso', type=Path)
    parser.add_argument('high_iso', type=Path)
    parser.add_argument('--affine', action='store_true', help='allow camera rotation and a larger initial shift')
    parser.add_argument('--reference-ev', type=float, default=0, help='known exposure difference in stops')
    parser.add_argument('--repeat', type=int, default=1, help='fresh runs per method, alternating execution order')
    parser.add_argument('--analytic-first', action='store_true', help='run the new filter first on the first trial')
    parser.add_argument('--reuse-before', action='store_true',
                        help='pre-render the untreated PNG so neither worker encodes a temporary reference DNG')
    baseline = parser.add_mutually_exclusive_group()
    baseline.add_argument('--previous-ai', type=Path, help='old executable with bundled Bayer AI')
    baseline.add_argument('--previous-analytic', type=Path,
                          help='use an earlier mathematical worker instead of AI, e.g. for X-Trans')
    parser.add_argument('--delta-e', action='store_true', help='estimate CIEDE2000 using the D65 DNG matrix')
    args = parser.parse_args()
    cv2.setNumThreads(2)
    binary = args.binary.resolve()
    low, high = args.low_iso.resolve(), args.high_iso.resolve()
    if args.repeat < 1:
        parser.error('Use at least one trial')
    if not -16 <= args.reference_ev <= 16:
        parser.error('Reference exposure adjustment must be between -16 and 16 EV')
    low_hash, high_hash = digest(low), digest(high)
    if low_hash == high_hash:
        parser.error('Choose two different RAW exposures')
    methods = {}
    if args.previous_analytic:
        methods['trial'] = (args.previous_analytic.resolve(), 'analytic')
    elif args.previous_ai:
        methods['auto'] = (args.previous_ai.resolve(), 'auto')
    methods['analytic'] = (binary, 'analytic')
    with tempfile.TemporaryDirectory() as temp:
        root = Path(temp)
        # Strength zero uses the reference demosaicer. Keep the linear images
        # on disk until after timing so they do not inflate peak memory.
        preview = root / 'high' / 'before.png'
        if args.reuse_before:
            run(binary, high, root / 'high', 'analytic', 0)
        trials, files = run_trials(methods, high, root, args.repeat, args.analytic_first,
                                   preview if args.reuse_before else None)
        if not args.reuse_before:
            run(binary, high, root / 'high', 'analytic', 0)
        run(binary, low, root / 'low', 'analytic', 0)
        reference = original(root / 'low')
        source = original(root / 'high')
        before = digest(preview)
        outputs = {}
        for key, path in files.items():
            if digest(path.parent / 'before.png') != before:
                raise ValueError('Workers produced different untreated previews')
            if path.stat().st_size != source.nbytes:
                raise ValueError('Unexpected linear RGB buffer size')
            outputs[key] = np.memmap(path, mode='r', dtype='<u2', shape=source.shape)
        xyz = d65_matrix(root / 'high' / 'result.dng') if args.delta_e else None
        result = compare(source, reference, outputs, args.affine, args.reference_ev, xyz)
        outputs.clear()  # release the mappings before removing the directory on Windows
    if (low_hash, high_hash) != (digest(low), digest(high)):
        raise ValueError('Source changed during comparison')
    result.update(low_sha256=low_hash, high_sha256=high_hash, trials=trials,
                  affine=args.affine, reference_ev=args.reference_ev, analytic_first=args.analytic_first,
                  reuse_before=args.reuse_before)
    print(json.dumps(result, indent=2))


if __name__ == '__main__':
    main()
