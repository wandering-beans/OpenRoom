"""Compatibility entry points. Night Mist is implemented in crates/virtual-filter.

    cargo run --release --manifest-path crates/virtual-filter/Cargo.toml -- input.jpg output.png
"""

import ctypes
import os
import shutil
import subprocess
import sys
from functools import cache
from pathlib import Path

import numpy as np


DEFAULT_STRENGTH = 50.0
LUMA_WEIGHTS = np.array([0.2126, 0.7152, 0.0722], dtype=np.float32)


# Standalone prototype utilities retained for Python callers and PSF tests.
# Both Night Mist entry points below run the Rust engine.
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


@cache
def _native_artifacts():
    root = Path(__file__).resolve().parents[1]
    crate = root / "crates" / "virtual-filter"
    release = Path(os.environ.get("CARGO_TARGET_DIR", root / "target")).resolve() / "release"
    if sys.platform == "win32":
        library, binary = "openroom_virtual_filter.dll", "openroom-virtual-filter.exe"
    else:
        extension = "dylib" if sys.platform == "darwin" else "so"
        library, binary = f"libopenroom_virtual_filter.{extension}", "openroom-virtual-filter"
    artifacts = (release / library, release / binary)
    inputs = [crate / "Cargo.toml", crate / "Cargo.lock", *(crate / "src").rglob("*.rs")]
    if (not all(path.is_file() for path in artifacts)
            or min(p.stat().st_mtime_ns for p in artifacts) < max(p.stat().st_mtime_ns for p in inputs)):
        cargo = shutil.which("cargo") or ("cargo" if os.name == "nt" else root / "scripts/cargo-local.sh")
        subprocess.run([cargo, "build", "--release", "--locked", "--manifest-path",
                        crate / "Cargo.toml", "--target-dir", release.parent], check=True)
    return artifacts


@cache
def _native_filter():
    library, _ = _native_artifacts()
    function = ctypes.CDLL(str(library)).openroom_night_mist
    function.argtypes = [np.ctypeslib.ndpointer(dtype=np.float32, flags="C_CONTIGUOUS"),
                         ctypes.c_size_t, ctypes.c_size_t, ctypes.c_float, ctypes.c_bool]
    function.restype = ctypes.c_bool
    return function


def apply_night_mist(linear, strength=DEFAULT_STRENGTH, *, point_sources=False):
    if not 0 <= strength <= 100:
        raise ValueError("Strength must be between 0 and 100")
    if linear.ndim != 3 or linear.shape[2] != 3 or not linear.size:
        raise ValueError("Expected a non-empty linear RGB image")
    if strength == 0:
        return linear.copy()
    result = np.array(linear, dtype=np.float32, order="C", copy=True)
    h, w = result.shape[:2]
    if not _native_filter()(result, w, h, strength, point_sources):
        raise RuntimeError("Rust Night Mist processing failed")
    return result


def render_night_mist(source, output, strength=DEFAULT_STRENGTH, *, point_sources=True):
    if not 0 <= strength <= 100:
        raise ValueError("Strength must be between 0 and 100")
    _, binary = _native_artifacts()
    subprocess.run([binary, source, output, "--strength", str(strength),
                    "--point-sources" if point_sources else "--no-point-sources"], check=True)


if __name__ == "__main__":
    _, binary = _native_artifacts()
    sys.exit(subprocess.run([binary, *sys.argv[1:]]).returncode)
