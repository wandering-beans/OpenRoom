import tempfile
import unittest
from io import BytesIO
from pathlib import Path

import numpy as np
from PIL import Image, ImageCms

from virtual_filter import (LUMA_WEIGHTS, apply_night_mist, apply_psf,
                            night_mist_psf, render_night_mist, source_areas)


class OpticalFilterTests(unittest.TestCase):
    def test_isolated_glint_retains_its_peak_and_fades_to_a_low_wing(self):
        for width in (600, 1200):
            source = np.zeros((51, width, 3), dtype=np.float32)
            center = width // 2
            source[25, center] = 1
            row = apply_night_mist(source, 100, point_sources=True)[25, :, 0]
            samples = row[center + np.arange(9) * (width // 600)]
            self.assertAlmostEqual(samples[0], 1, places=3)
            wing = samples[1:5]
            # A single bright pixel retains a compact core instead of painting
            # a 30%-bright disk over the texture around every tiny reflection.
            self.assertGreater(wing[0], 0)
            self.assertLess(wing[0], 0.05)
            self.assertTrue(np.all(np.diff(wing) < 0))
            self.assertLess(samples[-1], 0.03)

    def test_glass_reflections_keep_bright_centers_and_gradual_rims(self):
        source = np.full((160, 600, 3), 0.025, dtype=np.float32)
        source[50:125, 70:280] = 0.09
        y, x = np.ogrid[:160, :600]
        glints = [(115, 4), (185, 16), (219, 9)]
        for center, radius in glints:
            source[(x - center)**2 + (y - 80)**2 <= radius**2] = 1
        row = apply_night_mist(source, 100, point_sources=True)[80, :, 0]
        for center, radius in glints:
            rim = center + radius
            self.assertTrue(0.95 < row[center] < 1.1)
            self.assertLess(np.abs(np.diff(row[rim - 3:rim + 5])).max(), 0.35)

    def test_brightening_ramp_does_not_develop_a_dark_outline(self):
        source = np.full((160, 400, 3), 0.025, dtype=np.float32)
        source[20:140, 55:340] = 0.60
        ramp = np.minimum(0.60 + np.arange(40) * 0.018, 0.985)
        source[60:100, 100:280] = ramp[:, None, None]
        result = apply_night_mist(source, 100, point_sources=True)
        self.assertGreater(np.diff(result[61:83, 180, 0]).min(), 0)

    def test_near_white_core_stays_brighter_than_the_surrounding_reflection(self):
        source = np.full((160, 400, 3), 0.025, dtype=np.float32)
        source[40:120, 60:260] = [0.73, 0.61, 0.48]
        source[65:78, 90:225] = 0.98
        result = apply_night_mist(source, 100, point_sources=True)
        np.testing.assert_allclose(result[70, 150], source[70, 150], atol=0.02)
        self.assertGreater(result[70, 150].min(), result[79, 150].max())
        self.assertGreater(result[100, 263].min(), source[100, 263].max())
        # Across the rim, avoid both a single bright step and a dark outline.
        steps = np.diff(result[62:72, 150] @ LUMA_WEIGHTS)
        self.assertGreaterEqual(steps.min(), 0)
        self.assertLess(steps.max(), 0.10)

    def test_extended_light_softens_the_edge_and_reaches_farther(self):
        source = np.zeros((96, 400, 3), dtype=np.float32)
        source[:, :200] = 1
        narrow = apply_psf(source, night_mist_psf(400))[48, :, 0]
        full = apply_night_mist(source, 100)
        edge = full[48, :, 0]
        self.assertLess(edge[199] - edge[200], 0.65 * (narrow[199] - narrow[200]))
        self.assertGreater(edge[218], narrow[218] + 0.05)
        self.assertLess(np.diff(edge).max(), 1e-5)
        np.testing.assert_allclose(full.sum(dtype=np.float64), source.sum(dtype=np.float64), rtol=1e-6)
        np.testing.assert_allclose(apply_night_mist(source, 50), (source + full) / 2, atol=1e-6)

    def test_halo_reach_follows_each_disk_in_the_same_frame(self):
        source = np.zeros((200, 600, 3), dtype=np.float32)
        y, x = np.ogrid[:200, :600]
        disks = [(75, 2), (240, 10), (450, 36)]
        for center, radius in disks:
            source[(x - center)**2 + (y - 100)**2 <= radius**2] = 1
        for estimate in (False, True):
            result = apply_night_mist(source, 100, point_sources=estimate)
            reach = []
            for center, radius in disks:
                edge = center + radius
                ray = result[100, edge + 1:edge + 76, 0]
                reach.append(np.count_nonzero(ray >= 0.01))
            self.assertGreater(reach[0], 0)
            self.assertGreater(reach[1], 2 * reach[0])
            self.assertGreater(reach[2], 2 * reach[1])
            if estimate:
                # The large disk should fade across its rim, with a faint
                # tail still visible more than a disk radius into the dark.
                center, radius = disks[-1]
                rim = center + radius
                self.assertLess(result[100, rim, 0] - result[100, rim + 1, 0], 0.4)
                self.assertGreater(reach[-1], 1.25 * radius)

    def test_separate_marks_merge_only_when_connected(self):
        mask = np.array([[1, 0, 1, 0, 0, 1], [0, 1, 0, 0, 0, 1]], dtype=bool)
        np.testing.assert_array_equal(source_areas(mask), [[3, 0, 3, 0, 0, 2], [0, 3, 0, 0, 0, 2]])

    def test_overlapping_glints_limit_only_the_added_halo(self):
        source = np.zeros((81, 121, 3), dtype=np.float32)
        source[32:49:2, 52:69:2] = [1, 1, 0.5]
        base = apply_night_mist(source, 100)
        extra = apply_night_mist(source, 100, point_sources=True) - base
        peak = (extra @ np.array([0.2126, 0.7152, 0.0722])).max()
        self.assertGreater(peak, 0)
        self.assertLess(peak, 0.32)
        self.assertLessEqual((base + extra).max(), 1.00001)
        np.testing.assert_allclose(extra[:, :, 2], 0.5 * extra[:, :, 0], atol=1e-6)

    def test_estimated_light_is_local_and_follows_filter_strength(self):
        source = np.zeros((81, 121, 3), dtype=np.float32)
        source[40, 35] = [1, 1, 0.5]
        base = apply_night_mist(source, 100)
        full = apply_night_mist(source, 100, point_sources=True)
        extra = full - base
        self.assertGreater(extra[40, 36, 0], 0.001)
        self.assertAlmostEqual(extra[40, 36, 2], 0.5 * extra[40, 36, 0], places=5)
        np.testing.assert_allclose(extra[:, 40:], 0, atol=1e-4)
        np.testing.assert_array_equal(apply_night_mist(source, 0, point_sources=True), source)
        np.testing.assert_allclose(apply_night_mist(source, 50, point_sources=True),
                                   (source + full) / 2, atol=1e-6)

    def test_flat_bright_field_and_dim_points_do_not_create_extra_light(self):
        field = np.full((19, 29, 3), 0.85, dtype=np.float32)
        dim = np.zeros_like(field)
        dim[9, 14] = 0.3
        for img in (field, dim):
            np.testing.assert_allclose(apply_night_mist(img, 100, point_sources=True),
                                       apply_night_mist(img, 100), atol=2e-6)

    def test_strength_interpolates_any_psf_in_linear_light(self):
        source = np.zeros((9, 13, 3), dtype=np.float32)
        source[4, 6] = [4, 2, 1]
        tinted = np.zeros((3, 5, 3), dtype=np.float32)
        tinted[1, 4] = [0.9, 0.5, 0.2]
        for kernel in (night_mist_psf(13), tinted):
            full = apply_psf(source, kernel, 100)
            np.testing.assert_array_equal(apply_psf(source, kernel, 0), source)
            partial = apply_psf(source, kernel, 37.5)
            np.testing.assert_allclose(partial, 0.625 * source + 0.375 * full, atol=1e-6)

    def test_strength_requires_a_finite_percentage(self):
        source = np.ones((1, 1, 3))
        for invalid in (-1, 101, np.nan, np.inf):
            with self.assertRaises(ValueError):
                apply_psf(source, np.ones((1, 1)), invalid)

    def test_night_mist_redistributes_light_and_keeps_hdr(self):
        source = np.zeros((101, 125, 3), dtype=np.float32)
        source[50, 62] = [4, 2, 1]
        kernel = night_mist_psf(125)
        result = apply_psf(source, kernel)
        np.testing.assert_allclose(result.sum((0, 1), dtype=np.float64), [4, 2, 1], atol=1e-5)
        self.assertGreater(result[50, 62, 0], 1)
        self.assertGreater(result[50, 70, 0], 0.0001)
        np.testing.assert_allclose(apply_psf(2 * source, kernel), 2 * result, atol=1e-6)

    def test_uniform_field_is_uniform_even_at_edges(self):
        field = np.full((9, 13, 3), 0.18, dtype=np.float32)
        np.testing.assert_allclose(apply_psf(field, night_mist_psf(13)), field, atol=1e-6)

    def test_dark_border_variation_does_not_emit_light(self):
        y, x = np.ogrid[:100, :160]
        bump = 0.003 + 0.002 * np.exp(-((x - 67) / 38)**2 - y / 26)
        source = np.repeat(bump[:, :, None], 3, axis=2).astype(np.float32)
        source[78:94, 120:136] = 1
        result = apply_night_mist(source, 100, point_sources=True)
        self.assertLess(result[0, 67].max(), 0.01)
        self.assertGreater(result[84, 136].min(), source[84, 136].max())

    def test_default_photo_render_approaches_both_no05_references(self):
        photos = Path(__file__).resolve().parents[1] / "samples/virtual-filter/kenko"
        scenes = ("glassware", "backlit-portrait")
        if not all((photos / scene / "black-mist-no05.jpg").is_file() for scene in scenes):
            self.skipTest("Local Kenko comparison photographs are not installed")
        srgb = ImageCms.createProfile("sRGB")

        def display_rgb(path):
            with Image.open(path) as photo:
                profile = ImageCms.ImageCmsProfile(BytesIO(photo.info["icc_profile"]))
                rgb = ImageCms.profileToProfile(photo, profile, srgb, outputMode="RGB")
                return np.asarray(rgb.resize((480, 320), Image.Resampling.LANCZOS), dtype=np.float32)

        with tempfile.TemporaryDirectory() as folder:
            output = Path(folder) / "filtered.png"
            for scene in scenes:
                with self.subTest(scene=scene):
                    source = photos / scene / "unfiltered.jpg"
                    target = display_rgb(photos / scene / "black-mist-no05.jpg")
                    render_night_mist(source, output, 100)
                    original_error = np.abs(display_rgb(source) - target).mean()
                    photo_error = np.abs(display_rgb(output) - target).mean()
                    # The glassware reference also captures light from outside the frame.
                    if scene == "glassware":
                        self.assertLess(photo_error, original_error)
                    else:
                        self.assertLess(photo_error, 0.45 * original_error)

    def test_night_mist_keeps_the_halo_close_to_a_highlight(self):
        kernel = night_mist_psf(1000)
        radius = np.arange(kernel.shape[0]) - kernel.shape[0] // 2
        distance = np.hypot(radius[:, None], radius)
        # At full strength, keep a visible inner halo and little light beyond
        # 5% of the frame's long edge, where it would lift distant shadows.
        self.assertGreater(kernel[(distance >= 2) & (distance <= 10)].sum(), 0.15)
        self.assertLess(kernel[distance > 50].sum(), 0.01)

    def test_directional_color_kernel_is_centered_without_wraparound(self):
        source = np.zeros((11, 13, 3), dtype=np.float32)
        source[5, 6] = 1
        source[1, -1, 0] = 1
        kernel = np.zeros((3, 5, 3), dtype=np.float32)
        kernel[1, 4, 0], kernel[0, 2, 1], kernel[1, 2, 2] = 1, 0.5, 1
        result = apply_psf(source, kernel)
        np.testing.assert_allclose([result[5, 8, 0], result[4, 6, 1], result[5, 6, 2]],
                                   [1, 0.5, 1], atol=1e-6)
        self.assertAlmostEqual(result[1, 1, 0], 0, places=6)


if __name__ == "__main__":
    unittest.main()
