"""Render the Night Mist prototype. Requires NumPy and Pillow.

    python3 scripts/virtual_filter.py unfiltered.jpg night-mist.png --strength 37.5 --point-sources
"""

import argparse
from io import BytesIO
from pathlib import Path

import numpy as np
from PIL import Image, ImageCms, ImageOps


DEFAULT_STRENGTH = 50.0
LUMA_WEIGHTS = np.array([0.2126, 0.7152, 0.0722], dtype=np.float32)


def night_mist_psf(long_edge):
    """Approximate the extra scattering from a neutral mist filter.

    The two Gaussian lobes are prototype design choices. Widths are fractions
    of the full frame, so resizing a preview preserves the apparent halo.
    """
    # Keep most scattered light near its source; the faint outer halo should
    # not wash out dark subject detail several percent of a frame away.
    return scattering_psf(long_edge, [(0.006, 0.33), (0.025, 0.065)])


def scattering_psf(long_edge, lobes):
    """Build normalized Gaussian lobes; the remaining light stays at the center."""
    if long_edge < 1:
        raise ValueError("Expected a positive frame size")
    radius = int(np.ceil(3 * max(width for width, _ in lobes) * long_edge))
    axis = np.arange(-radius, radius + 1, dtype=np.float32)
    distance_squared = axis[:, None] ** 2 + axis[None, :] ** 2
    kernel = np.zeros_like(distance_squared)
    kernel[radius, radius] = 1 - sum(weight for _, weight in lobes)
    for width, weight in lobes:
        lobe = np.exp(-distance_squared / (2 * (width * long_edge) ** 2))
        kernel += lobe * (weight / lobe.sum(dtype=np.float64))
    return kernel


def apply_psf(linear_rgb, kernel, strength=100.0, *, boundary="symmetric"):
    """Convolve linear-light RGB or a single intensity plane (H x W x 1).

    A 2D kernel is achromatic. One kernel per RGB band (H x W x 3) can
    model wavelength-dependent scattering. Kernel sums include transmission.
    The frame is extended by reflection by default. Values above 1
    are valid scene highlights and remain unclipped. Strength (0–100%)
    interpolates between the identity and the full filter in linear light.
    """
    if linear_rgb.ndim != 3 or linear_rgb.shape[2] not in (1, 3) or not linear_rgb.size:
        raise ValueError("Expected a non-empty intensity or linear RGB image")
    if kernel.ndim not in (2, 3) or (kernel.ndim == 3 and kernel.shape[2] != linear_rgb.shape[2]):
        raise ValueError("Expected a 2D PSF or one PSF per input band")
    kh, kw = kernel.shape[:2]
    if kh % 2 == 0 or kw % 2 == 0 or not np.isfinite(kernel).all() or (kernel < 0).any():
        raise ValueError("An intensity PSF needs odd dimensions and finite, nonnegative weights")
    if not 0 <= strength <= 100:
        raise ValueError("Strength must be between 0 and 100")
    if strength == 0:
        return linear_rgb.copy()
    if strength < 100:
        fraction = strength / 100
        kernel = kernel * fraction
        kernel[kh // 2, kw // 2] += 1 - fraction
    height, width, _ = linear_rgb.shape
    shape = (height + kh - 1, width + kw - 1)
    padding = ((kh // 2, kh // 2), (kw // 2, kw // 2))
    shared = np.fft.rfft2(kernel, s=shape, axes=(0, 1)) if kernel.ndim == 2 else None
    result = np.empty(linear_rgb.shape, dtype=np.float32)
    for channel in range(linear_rgb.shape[2]):
        plane = np.pad(linear_rgb[:, :, channel], padding, mode=boundary)
        transfer = shared if shared is not None else np.fft.rfft2(
            kernel[:, :, channel], s=shape, axes=(0, 1)
        )
        scattered = np.fft.irfft2(np.fft.rfft2(plane) * transfer, s=shape, axes=(0, 1))
        # Skip the reflected border and the offset of the centered kernel.
        result[:, :, channel] = scattered[kh - 1:, kw - 1:]
    return result


def source_areas(lit):
    """Count pixels in each 8-connected highlight, including thin diagonal glints."""
    labels = np.zeros(lit.shape, dtype=np.int32)
    parents = [0]

    def root(label):
        while parents[label] != label:
            parents[label] = parents[parents[label]]
            label = parents[label]
        return label

    for y, row in enumerate(lit):
        edges = np.flatnonzero(np.diff(row, prepend=False, append=False))
        for left, right in edges.reshape(-1, 2):
            above = labels[y-1, max(0, left-1):right+1] if y else []
            neighbors = np.unique(above)
            neighbors = neighbors[neighbors != 0]
            if len(neighbors):
                label = root(neighbors[0])
                for other in neighbors[1:]:
                    parents[root(other)] = label
            else:
                label = len(parents)
                parents.append(label)
            labels[y, left:right] = label
    roots = np.array([root(i) for i in range(len(parents))], dtype=np.int32)
    labels = roots[labels]
    sizes = np.bincount(labels.ravel())
    sizes[0] = 0
    return sizes[labels].astype(np.float32)


def glint_core(linear, bright):
    """Estimate the retained core and inner halo of a bright reflection."""
    # The narrow core fades within 1/600 of the long edge. The wing stays
    # near 30% of the peak for the next few samples before tapering away.
    spacing = max(linear.shape[:2]) / 600
    radius = int(np.ceil(10 * spacing))
    axis = np.arange(-radius, radius + 1, dtype=np.float32) / spacing
    r = np.hypot(axis[:, None], axis)
    core = 0.70 * np.exp(-5 * r**2)
    wing = 0.30 * np.exp(-0.002 * r**2 - 0.5 * (np.maximum(r - 4, 0) / 2)**2)
    profile = core + wing

    # Average overlapping core estimates, favoring the nearest bright pixels.
    # For one emitter this reduces to its RGB times the radial profile.
    weights = profile**3
    seed = bright**2
    density = apply_psf(seed[:, :, None], weights, boundary="constant")[:, :, 0]
    light = linear * (seed * bright)[:, :, None]
    estimate = apply_psf(light, weights * profile, boundary="constant")
    inverse_density = np.maximum(density, 0) / (density**2 + 1e-6)
    return estimate * inverse_density[:, :, None]


def apply_night_mist(linear, strength=DEFAULT_STRENGTH, *, point_sources=False):
    if not 0 <= strength <= 100:
        raise ValueError("Strength must be between 0 and 100")
    if strength == 0:
        return linear.copy()
    long_edge = max(linear.shape[:2])
    kernel = night_mist_psf(long_edge)
    luma = linear @ LUMA_WEIGHTS
    bright = np.clip((luma - 0.55) / 0.4, 0, 1)
    if not bright.any():
        return apply_psf(linear, kernel, strength)

    area = source_areas(bright > 0)
    # Equivalent disk radius determines the halo width of the emitting source.
    # Interpolate adjacent Gaussian variances so widths do not jump at a bin edge.
    widths = np.array([0.0025, 0.009, 0.025, 0.075], dtype=np.float32)
    sigma = np.clip(0.45 * np.sqrt(area / np.pi) / long_edge, widths[0], widths[-1])
    slot = np.searchsorted(widths, sigma, side="right").clip(1, len(widths) - 1)
    low, high = widths[slot - 1], widths[slot]
    mix = (sigma**2 - low**2) / (high**2 - low**2)

    # A bright rim on a lit surface contains both the surface light and the
    # reflection. Taking both away can turn a rising intensity ramp into a dip.
    background = apply_psf(linear * (1 - bright[:, :, None]),
                           scattering_psf(long_edge, [(0.018, 1.0)]))
    # Allow nearby midtones covering a third of the kernel to set the baseline.
    background_luma = np.clip(3 * (background @ LUMA_WEIGHTS), 0, 0.55)
    excess_fraction = np.maximum(luma - background_luma, 0) / np.maximum(luma, 1e-6)
    emitted = linear * np.minimum(bright, excess_fraction)[:, :, None]
    scattered_fraction = 0.395 + 0.3 * (sigma - widths[0]) / (widths[-1] - widths[0])
    scattered = emitted * scattered_fraction[:, :, None]
    # Feather the core of resolved highlights over a few pixels. An isolated
    # pinpoint keeps its sharp center even when the surrounding halo is visible.
    core = emitted - scattered
    feather = np.clip((sigma - widths[0]) / (widths[1] - widths[0]), 0, 1)
    soft_core = core * (0.75 * feather[:, :, None])
    result = apply_psf(linear - emitted, kernel) + (core - soft_core)
    result += apply_psf(soft_core, scattering_psf(long_edge, [(0.003, 1.0)]))
    if point_sources:
        base = apply_psf(linear, kernel)
        base_luma = base @ LUMA_WEIGHTS
        prominence = np.maximum(luma - base_luma, 0)
        missing = 16 * prominence * bright**2 / np.maximum(luma, 1e-6)
        inferred = linear * missing[:, :, None]
        halo = np.zeros_like(result)

    for i, width in enumerate(widths):
        weight = np.where(slot == i + 1, 1 - mix, 0) + np.where(slot == i, mix, 0)
        if not np.any((weight > 0) & (bright > 0)):
            continue
        # A broad shoulder and a fainter tail share the same scattered light.
        spread = scattering_psf(long_edge, [(1.15 * float(width), 0.65),
                                            (1.9 * float(width), 0.35)])
        result += apply_psf(scattered * weight[:, :, None], spread)
        if point_sources:
            halo += apply_psf(inferred * weight[:, :, None], spread, boundary="constant")

    if point_sources:
        # Compress only overlapping estimates, with a shared gain to retain hue.
        halo_luma = halo @ LUMA_WEIGHTS
        excess = np.maximum(halo_luma - 0.24, 0)
        limited = np.minimum(halo_luma, 0.24) + excess / (1 + excess / 0.08)
        gain = np.ones_like(halo_luma)
        np.divide(limited, halo_luma, out=gain, where=excess > 0)
        dark_surround = 1 - background_luma / 0.55
        added_peak = halo.max(axis=2) * gain
        headroom = np.maximum(1 - result.max(axis=2), 0)
        # Ease only the estimated light into display white, with one gain for RGB.
        room_gain = headroom / np.maximum(np.hypot(added_peak, headroom), 1e-6)
        gain *= 1 - dark_surround * (1 - room_gain)
        result += halo * gain[:, :, None]
        # A recorded near-white patch can underestimate the incident light.
        # Restore its direct component only where the neighborhood is bright too.
        support = np.clip((base_luma - 0.78) / 0.18, 0, 1)
        confidence = feather * bright * support**2 * (3 - 2 * support)
        core_target = 0.8 * linear + 0.2 * base
        recovered = confidence[:, :, None] * np.maximum(core_target - result, 0)
        # Feather the entire correction so its mask cannot trace the bright rim.
        result += apply_psf(recovered, scattering_psf(long_edge, [(0.005, 1.0)]))
        # Feather the core and halo together at strong reflections on dark surfaces.
        rim_weight = (1 - 0.1 * bright) * dark_surround * np.clip(halo_luma / 0.24, 0, 1)
        diffused = apply_psf(result, scattering_psf(long_edge, [(0.0027, 1.0)]))
        result += rim_weight[:, :, None] * (diffused - result)
        retained = glint_core(linear, bright)
        core_luma = retained @ LUMA_WEIGHTS
        deficit = np.maximum(core_luma - result @ LUMA_WEIGHTS, 0)
        result += retained * (dark_surround * deficit / np.maximum(core_luma, 1e-6))[:, :, None]
    return linear + (strength / 100) * (result - linear)


def render_night_mist(source, output, strength=DEFAULT_STRENGTH, *, point_sources=False):
    profile = ImageCms.ImageCmsProfile(ImageCms.createProfile("sRGB"))
    with Image.open(source) as photo:
        photo = ImageOps.exif_transpose(photo)
        if photo.info.get("icc_profile"):
            embedded = ImageCms.ImageCmsProfile(BytesIO(photo.info["icc_profile"]))
            photo = ImageCms.profileToProfile(photo, embedded, profile, outputMode="RGB")
        encoded = np.asarray(photo.convert("RGB"), dtype=np.float32) / 255
    linear = np.where(encoded <= 0.04045, encoded / 12.92, ((encoded + 0.055) / 1.055) ** 2.4)
    filtered = apply_night_mist(linear, strength, point_sources=point_sources)
    positive = np.maximum(filtered, 0)
    encoded = np.where(positive <= 0.0031308, 12.92 * positive, 1.055 * positive ** (1 / 2.4) - 0.055)
    pixels = np.rint(encoded.clip(0, 1) * 255).astype(np.uint8)
    Image.fromarray(pixels).save(output, format="PNG", icc_profile=profile.tobytes())


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path, help="Input photograph (JPEG or RGB PNG)")
    parser.add_argument("output", type=Path, help="Output PNG")
    parser.add_argument("--strength", type=float, default=DEFAULT_STRENGTH,
                        help="Virtual filter strength, 0 to 100 percent (default: %(default)g)")
    parser.add_argument("--point-sources", action="store_true",
                        help="Estimate an extra halo from bright, locally prominent highlights")
    args = parser.parse_args()
    if not 0 <= args.strength <= 100:
        parser.error("--strength must be between 0 and 100")
    if args.source.resolve() == args.output.resolve():
        parser.error("Use a separate path for the developed photo")
    render_night_mist(args.source, args.output, args.strength, point_sources=args.point_sources)
