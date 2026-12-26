//! GPU dispatch for RAW projection, camera calibration and display color.
use super::*;
use image::Rgba32FImage;
use std::sync::OnceLock;

#[repr(C)]
#[derive(Default)]
struct MaskParameters {
    crop: [f32; 4],
    ends: [f32; 4],
    controls: [f32; 4],
    target: [f32; 4],
}

enum Frame<'a> {
    InPlace(&'a mut Rgba32FImage),
    #[cfg(target_os = "macos")]
    Camera(&'a Rgba32FImage, &'a mut Rgba32FImage),
    Preview(
        &'a Rgba32FImage,
        &'a mut image::RgbaImage,
        &'a mut [[u32; 256]; 3],
    ),
}

#[repr(C, align(16))]
#[derive(Default)]
struct Parameters {
    dimensions_flags: [u32; 4],
    gains: [f32; 4],
    saturation: [f32; 4],
    vignette: [f32; 4],
    grain: [f32; 4],
    grading_control: [f32; 4],
    white_balance: [[f32; 4]; 3],
    to_wide: [[f32; 4]; 3],
    from_wide: [[f32; 4]; 3],
    grading: [[f32; 4]; 4],
    mixer: [[f32; 4]; 8],
    mask: MaskParameters,
    preview_rect: [f32; 4],
}
const _: () = assert!(std::mem::size_of::<Parameters>() == 32 * 16);
unsafe extern "C" {
    #[cfg(target_os = "windows")]
    fn openroom_d3d_release_input();
    fn openroom_gpu_color(
        pixels: *mut f32,
        pixel_bytes: usize,
        parameters: *const Parameters,
        parameter_bytes: usize,
        tone: *const f32,
        tone_bytes: usize,
        curves: *const f32,
        curve_bytes: usize,
        transfer: *const f32,
        transfer_bytes: usize,
        source: *const u8,
        source_bytes: usize,
        preview_input: *const f32,
        rgba: *mut u8,
        histogram: *mut u32,
        #[cfg(target_os = "macos")] input_capacity: usize,
        #[cfg(target_os = "macos")] output_capacity: usize,
        #[cfg(target_os = "windows")] input_generation: u64,
        #[cfg(target_os = "linux")] allow_test_cpu_device: bool,
    ) -> bool;
}
#[cfg(target_os = "windows")]
pub(crate) fn release_input() {
    // The bridge serializes release with any active dispatch.
    unsafe { openroom_d3d_release_input() }
}
fn padded(v: [f32; 3]) -> [f32; 4] {
    [v[0], v[1], v[2], 0.]
}

#[cfg(target_os = "macos")]
const METAL_SHADER: &str = concat!(
    include_str!("../native/mask_weight.h"),
    "\n",
    include_str!("../native/camera.h"),
    "\n",
    include_str!("../native/color.metal"),
    "\n",
    include_str!("../native/sensor.metal")
);

fn transfer_table() -> &'static [f32] {
    // Reuse the CPU transfer samples, including their interpolation and extended-range behavior.
    static TRANSFER: OnceLock<Vec<f32>> = OnceLock::new();
    TRANSFER.get_or_init(|| {
        let samples = (0..=4096)
            .map(|i| linear(i as f32 / 4096.))
            .chain((0..=65536).map(|i| srgb(i as f32 / 65536.)))
            .collect::<Vec<_>>();
        #[cfg(any(target_os = "windows", target_os = "linux"))]
        {
            // D3D's approximate pow loses color precision when HDR channels nearly cancel.
            // Sample the CPU transfer above white as well; keep the Metal table unchanged.
            let mut samples = samples;
            samples.extend((0..=65536).map(|i| linear(1. + i as f32 * (63. / 65536.))));
            samples.extend((0..=65536).map(|i| srgb(1. + (i as f32 / 1024.).powi(2))));
            samples
        }
        #[cfg(target_os = "macos")]
        samples
    })
}

pub(crate) fn disabled() -> bool {
    static DISABLED: OnceLock<bool> = OnceLock::new();
    *DISABLED.get_or_init(|| std::env::var("OPENROOM_DISABLE_GPU").as_deref() == Ok("1"))
}

// Compile the shared pipelines during the first sensor decode. Other callers
// still initialize lazily, and the same CPU fallback handles a missing device.
#[cfg(target_os = "macos")]
pub(crate) fn prepare_metal() {
    unsafe extern "C" {
        fn openroom_metal_prepare(source: *const u8, bytes: usize, tables: *const f32, size: usize);
    }
    static PREPARE: std::sync::Once = std::sync::Once::new();
    if !disabled() {
        PREPARE.call_once(|| {
            let _time = crate::timing::start("metal-prepare");
            let table = transfer_table();
            // SAFETY: both buffers have static storage, and lengths are in bytes.
            unsafe {
                openroom_metal_prepare(
                    METAL_SHADER.as_ptr(),
                    METAL_SHADER.len(),
                    table.as_ptr(),
                    std::mem::size_of_val(table),
                )
            }
        });
    }
}

#[cfg(target_os = "macos")]
#[repr(u32)]
pub(crate) enum Projection {
    Reduce,
    Demosaic,
    Optics,
    Exposure,
    Gaussian,
}

/// # Safety
/// Input and parameters must match the selected Metal kernel. Parameters are
/// copied and the source allocation is borrowed only during this call.
#[cfg(target_os = "macos")]
pub(crate) unsafe fn project<T, P>(
    kernel: Projection,
    input: &Vec<T>,
    range: std::ops::Range<usize>,
    output: &mut Rgba32FImage,
    params: &P,
) -> bool {
    use std::ffi::c_void;
    unsafe extern "C" {
        fn openroom_metal_project(
            pixels: *const c_void,
            bytes: usize,
            capacity: usize,
            output: *mut f32,
            output_capacity: usize,
            parameters: *const c_void,
            parameter_bytes: usize,
            width: u32,
            height: u32,
            kernel: Projection,
            shader: *const u8,
            shader_bytes: usize,
            transfer: *const f32,
            transfer_bytes: usize,
        ) -> bool;
    }
    let capacity = (input.capacity() - range.start) * std::mem::size_of::<T>();
    let input = &input[range];
    let table = transfer_table();
    unsafe {
        openroom_metal_project(
            input.as_ptr().cast(),
            std::mem::size_of_val(input),
            capacity,
            output.as_mut_ptr(),
            output.as_raw().capacity() * 4,
            std::ptr::from_ref(params).cast(),
            std::mem::size_of::<P>(),
            output.width(),
            output.height(),
            kernel,
            METAL_SHADER.as_ptr(),
            METAL_SHADER.len(),
            table.as_ptr(),
            std::mem::size_of_val(table),
        )
    }
}

pub(crate) fn apply_camera(
    pixels: &mut Rgba32FImage,
    transform: &crate::raw_color::RawTransform,
    neutral: [f32; 3],
) -> bool {
    let Some(table) = &transform.hue_sat else {
        return false;
    };
    let cells = table.values.as_flattened();
    // The native storage buffer is shared with the standard curve pass.
    if disabled() || table.srgb_encoding || cells.len() > 8 * 4097 {
        return false;
    }
    let (w, h) = pixels.dimensions();
    let params = || Parameters {
        dimensions_flags: [w, h, 1 << 18, 0],
        gains: padded(neutral),
        saturation: padded(table.dimensions.map(|n| n as f32)),
        to_wide: transform.matrix.map(padded),
        from_wide: transform.to_srgb.map(padded),
        ..Default::default()
    };
    let _timer = crate::timing::start("gpu-camera");
    #[cfg(target_os = "macos")]
    {
        let mut output = Rgba32FImage::from_raw(w, h, crate::frame_buffer(w, h)).unwrap();
        if dispatch(Frame::Camera(pixels, &mut output), params(), &[0.], cells) {
            *pixels = output;
            return true;
        }
        // Release the destination before the copy path allocates its scratch buffer.
    }
    dispatch(
        Frame::InPlace(pixels),
        params(),
        &[0.],
        cells,
        #[cfg(target_os = "windows")]
        0,
    )
}

fn dispatch(
    frame: Frame<'_>,
    params: Parameters,
    tone: &[f32],
    curves: &[f32],
    #[cfg(target_os = "windows")] input_generation: u64,
) -> bool {
    let transfer = transfer_table();
    #[cfg(target_os = "macos")]
    let shader = METAL_SHADER;
    #[cfg(target_os = "windows")]
    let shader = concat!(
        include_str!("../native/mask_weight.h"),
        "\n",
        include_str!("../native/camera.h"),
        "\n",
        include_str!("../native/color.hlsl"),
        "\n",
        include_str!("../native/preview.hlsl")
    );
    #[cfg(target_os = "linux")]
    let shader = include_bytes!(concat!(env!("OUT_DIR"), "/color.spv"));
    #[cfg(target_os = "linux")]
    let allow_test_cpu_device =
        cfg!(test) && std::env::var("OPENROOM_TEST_VULKAN_CPU").as_deref() == Ok("1");
    let pixel_bytes =
        params.dimensions_flags[0] as usize * params.dimensions_flags[1] as usize * 16;
    #[cfg(target_os = "macos")]
    let (input_capacity, output_capacity) = match &frame {
        Frame::Preview(input, output, _) => {
            (input.as_raw().capacity() * 4, output.as_raw().capacity())
        }
        Frame::Camera(input, output) => {
            assert_eq!(output.dimensions(), input.dimensions());
            (
                input.as_raw().capacity() * 4,
                output.as_raw().capacity() * 4,
            )
        }
        Frame::InPlace(_) => (0, 0),
    };
    let (in_place, preview_input, rgba, histogram) = match frame {
        Frame::InPlace(image) => (
            image.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        ),
        #[cfg(target_os = "macos")]
        Frame::Camera(input, output) => (
            output.as_mut_ptr(),
            input.as_ptr(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        ),
        Frame::Preview(input, output, bins) => {
            assert_eq!(output.dimensions(), input.dimensions());
            (
                std::ptr::null_mut(),
                input.as_ptr(),
                output.as_mut_ptr(),
                bins.as_mut_ptr().cast::<u32>(),
            )
        }
    };
    // SAFETY: the bridge is synchronous. Camera and packed outputs have independent storage.
    unsafe {
        openroom_gpu_color(
            in_place,
            pixel_bytes,
            &params,
            std::mem::size_of::<Parameters>(),
            tone.as_ptr(),
            std::mem::size_of_val(tone),
            curves.as_ptr(),
            curves.len() * 4,
            transfer.as_ptr(),
            transfer.len() * 4,
            shader.as_ptr(),
            shader.len(),
            preview_input,
            rgba,
            histogram,
            #[cfg(target_os = "macos")]
            input_capacity,
            #[cfg(target_os = "macos")]
            output_capacity,
            #[cfg(target_os = "windows")]
            input_generation,
            #[cfg(target_os = "linux")]
            allow_test_cpu_device,
        )
    }
}

impl ColorTransform {
    pub(crate) fn apply_gpu(&self, pixels: &mut Rgba32FImage, settings: &Settings) -> bool {
        let _stage = crate::timing::start("gpu-color-float");
        self.apply_gpu_color(
            Frame::InPlace(pixels),
            settings,
            0,
            MaskParameters::default(),
        )
    }

    pub(crate) fn gpu_preview(
        &self,
        pixels: &Rgba32FImage,
        settings: &Settings,
    ) -> Option<(image::RgbaImage, [Vec<u32>; 3])> {
        let (width, height) = pixels.dimensions();
        if u64::from(width) * u64::from(height) > openroom_media::MAX_DEVELOP_PIXELS
            || !self.gpu_supported(pixels)
            || std::env::var_os("AE_BENCH_FLOAT_PREVIEW").is_some()
        {
            return None;
        }
        let _stage = crate::timing::start("gpu-packed-preview");
        let mut image =
            image::RgbaImage::from_raw(width, height, crate::frame_buffer(width, height))?;
        let mut histogram = [[0u32; 256]; 3];
        self.apply_gpu_color(
            Frame::Preview(pixels, &mut image, &mut histogram),
            settings,
            0,
            MaskParameters::default(),
        )
        .then(|| (image, histogram.map(Vec::from)))
    }

    pub(crate) fn apply_gpu_mask(
        &self,
        pixels: &mut Rgba32FImage,
        settings: &Settings,
        mask: &crate::masks::Mask,
        crop: [f32; 4],
        aspect: f32,
    ) -> bool {
        let [shape] = mask.shapes.as_slice() else {
            return false;
        };
        if shape.operation == "subtract" || shape.on_inverted {
            return false;
        }
        let kind = match shape.kind.as_str() {
            "linear" => 1,
            "radial" => 2,
            "luminance" => 3,
            "color" => 4,
            _ => return false,
        };
        let flags = (kind << 12) | (u32::from(mask.invert) << 15);
        let target = if kind == 2 {
            let (sin, cos) = shape.rotation.sin_cos();
            [sin, cos, 0., 0.]
        } else if kind == 3 {
            [shape.range[0], shape.range[1], 0., 0.]
        } else {
            [shape.color[0], shape.color[1], shape.color[2], shape.radius]
        };
        let mask = MaskParameters {
            crop,
            ends: [shape.start[0], shape.start[1], shape.end[0], shape.end[1]],
            controls: [aspect, shape.feather, shape.opacity, mask.amount],
            target,
        };
        self.apply_gpu_color(Frame::InPlace(pixels), settings, flags, mask)
    }

    fn apply_gpu_color(
        &self,
        frame: Frame<'_>,
        settings: &Settings,
        mask_flags: u32,
        mask: MaskParameters,
    ) -> bool {
        let pixels = match &frame {
            Frame::InPlace(image) => &**image,
            #[cfg(target_os = "macos")]
            Frame::Camera(image, ..) => *image,
            Frame::Preview(image, ..) => *image,
        };
        if !self.gpu_supported(pixels) {
            return false;
        }
        let flags = (u32::from(matches!(frame, Frame::Preview(..))) << 19)
            | (u32::from(self.preview_view.is_some()) << 17)
            | mask_flags
            | u32::from(self.has_tone)
            | (u32::from(self.raster_wb.is_some()) << 1)
            | (u32::from(settings.monochrome) << 2)
            | self
                .has_curves
                .iter()
                .enumerate()
                .fold(0, |bits, (i, active)| {
                    bits | (u32::from(*active) << (4 + i))
                })
            | (u32::from(self.has_mixer) << 8)
            | (u32::from(self.has_global_grading) << 9)
            | (u32::from(self.raster.is_some()) << 10)
            | (u32::from(self.has_zone_grading) << 11)
            | (u32::from(settings.film_base.is_some()) << 16);
        let params = Parameters {
            mask,
            preview_rect: self
                .preview_view
                .unwrap_or([0, 0, pixels.width(), pixels.height()])
                .map(|v| v as f32),
            dimensions_flags: [pixels.width(), pixels.height(), flags, 0],
            gains: padded(self.gains),
            saturation: [
                self.camera_saturation,
                settings.saturation,
                settings.vibrance,
                0.,
            ],
            vignette: [
                settings.vignette,
                settings.vignette_midpoint,
                settings.vignette_feather,
                0.,
            ],
            grain: [
                settings.grain,
                settings.grain_size,
                settings.grain_roughness,
                0.,
            ],
            grading_control: [settings.grading_balance, settings.grading_blending, 0., 0.],
            white_balance: self.raster_wb.unwrap_or_default().map(padded),
            to_wide: self.curve_to_wide.map(padded),
            from_wide: self.curve_from_wide.map(padded),
            grading: self.grading.map(padded),
            mixer: std::array::from_fn(|i| {
                let [h, s, l] = self.mixer[i];
                [h, s, l, [0., 30., 60., 120., 180., 240., 270., 300.][i]]
            }),
        };
        // The shader only reads enabled channels. Keep its fixed offsets without
        // recomputing 16,388 identity samples on every ordinary slider frame.
        let mut curves = Vec::new();
        if self.has_curves.contains(&true) || self.raster.is_some() {
            curves.reserve_exact(if self.raster.is_some() {
                8 * 4097
            } else {
                4 * 4097
            });
            for channel in 0..4 {
                if !self.has_curves[channel] {
                    curves.resize(curves.len() + 4097, 0.);
                } else if self.curve_tables[channel].is_empty() {
                    curves.extend(
                        (0..=4096).map(|i| self.map_curve(i as f32 / 4096., channel, settings)),
                    );
                } else {
                    curves.extend_from_slice(&self.curve_tables[channel]);
                }
            }
        }
        if let Some(raster) = &self.raster {
            // Preserve the calibrated JPEG response: reuse its exact CPU samples in ProPhoto RGB.
            for channel in 0..3 {
                curves.extend(raster.white_balance.iter().map(|rgb| rgb[channel]));
            }
            curves.extend_from_slice(&raster.tone);
        }
        // One sample denotes an unused binding, just as for the tone table.
        let curves = if curves.is_empty() {
            &[0.][..]
        } else {
            &curves[..]
        };
        let tone = if self.has_tone {
            self.tone.as_slice()
        } else {
            &[0.]
        };
        dispatch(
            frame,
            params,
            tone,
            curves,
            #[cfg(target_os = "windows")]
            self.input_generation,
        )
    }

    pub(crate) fn gpu_supported(&self, pixels: &Rgba32FImage) -> bool {
        // A region uses the same backend as its full image, including at rounding boundaries.
        // Standalone small previews are cheaper on CPU.
        self.preview_view.map_or((pixels.len() / 4) as u64, |v| {
            u64::from(v[2]) * u64::from(v[3])
        }) >= 512 * 512
            && self.raw.is_none()
            && !disabled()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "requires a Metal, Direct3D or Vulkan device"]
    fn packed_preview_matches_float_readback_and_cpu_histogram() {
        use image::{Rgba, Rgba32FImage};
        let input = Rgba32FImage::from_fn(1021, 683, |x, y| {
            Rgba([
                x as f32 / 577. - 0.2,
                y as f32 / 549.,
                ((x + y) % 256) as f32 / 255.,
                match x % 5 {
                    0 => 0.,
                    1 => 0.5 / 255.,
                    2 => f32::from_bits((0.5f32 / 255.).to_bits() - 1),
                    3 => 0.5,
                    _ => 1.,
                },
            ])
        });
        let original = input.clone();
        for settings in [
            Settings::default(),
            Settings {
                contrast: 18.,
                saturation: 22.,
                vignette: -45.,
                ..Default::default()
            },
        ] {
            let mut transform = ColorTransform::new(&settings);
            let mut reference = input.clone();
            assert!(transform.apply_gpu(&mut reference, &settings));
            let reference = crate::preview_pixels(&reference);
            let (packed, bins) = transform
                .gpu_preview(&input, &settings)
                .expect("GPU packing");
            assert!(
                input.as_raw() == original.as_raw(),
                "the cached linear pixels must stay reusable"
            );
            assert!(reference == packed);
            assert_eq!(crate::histogram(&reference), bins);
            let tile = image::imageops::crop_imm(&input, 11, 23, 203, 151).to_image();
            assert!(transform.gpu_preview(&tile, &settings).is_none());
            transform.preview_view = Some([11, 23, input.width(), input.height()]);
            let (tile, _) = transform
                .gpu_preview(&tile, &settings)
                .expect("GPU viewport");
            assert_eq!(
                tile,
                image::imageops::crop_imm(&packed, 11, 23, 203, 151).to_image()
            );
        }
        // Cross a packed tile boundary in the middle of a row, with coordinate-sensitive color.
        let settings = Settings {
            vignette: -51.,
            grain: 12.,
            ..Default::default()
        };
        let transform = ColorTransform::new(&settings);
        let input = Rgba32FImage::from_pixel(2051, 1027, Rgba([0.3, 0.2, 0.4, 1.]));
        let mut reference = input.clone();
        assert!(transform.apply_gpu(&mut reference, &settings));
        let reference = crate::preview_pixels(&reference);
        let (packed, bins) = transform.gpu_preview(&input, &settings).unwrap();
        assert!(packed == reference);
        assert_eq!(bins, crate::histogram(&reference));
        #[cfg(target_os = "windows")]
        {
            // The final tile is shorter than the first. Reuse it with new controls, then
            // replace the source at the very same dimensions and verify every byte and bin.
            let mut input = input;
            for (generation, contrast) in [(u64::MAX, 7.), (u64::MAX, -13.), (u64::MAX - 1, -13.)] {
                if generation != u64::MAX {
                    input.put_pixel(2050, 1026, Rgba([0.; 4]));
                }
                let edit = Settings {
                    contrast,
                    ..settings.clone()
                };
                let mut transform = ColorTransform::new(&edit);
                let expected = transform.gpu_preview(&input, &edit).unwrap();
                transform.input_generation = generation;
                assert!(transform.gpu_preview(&input, &edit).unwrap() == expected);
                // A zoom draft must not disturb the larger, multi-tile input.
                let mut draft_transform = ColorTransform::new(&edit);
                draft_transform.preview_view = Some([39, 23, input.width(), input.height()]);
                draft_transform.input_generation = u64::MAX - 2;
                let draft = image::imageops::crop_imm(&input, 39, 23, 381, 227).to_image();
                let (image, bins) = draft_transform.gpu_preview(&draft, &edit).unwrap();
                assert!(
                    image == image::imageops::crop_imm(&expected.0, 39, 23, 381, 227).to_image()
                );
                assert_eq!(bins, crate::histogram(&image));
                assert!(transform.gpu_preview(&input, &edit).unwrap() == expected);
            }
            {
                release_input();
                input.put_pixel(2050, 1026, Rgba([1.; 4]));
                let mut transform = ColorTransform::new(&settings);
                let expected = transform.gpu_preview(&input, &settings).unwrap();
                transform.input_generation = u64::MAX - 1;
                assert!(transform.gpu_preview(&input, &settings).unwrap() == expected);
            }
        }
        // A 4096-square original crosses Direct3D's 65535-group X limit by one group.
        let mut large = Rgba32FImage::from_pixel(4096, 4096, Rgba([0.2, 0.3, 0.4, 1.]));
        large.put_pixel(4095, 4095, Rgba([0.; 4]));
        let settings = Settings::default();
        let (packed, bins) = ColorTransform::new(&settings)
            .gpu_preview(&large, &settings)
            .unwrap();
        assert_eq!(packed.get_pixel(4094, 4095), packed.get_pixel(0, 0));
        assert_eq!(packed.get_pixel(4095, 4095)[3], 0);
        for (channel, counts) in bins.iter().enumerate() {
            assert_eq!(
                counts[packed.get_pixel(0, 0)[channel] as usize],
                4096 * 4096 - 1
            );
        }
    }
    use image::Rgba;
    use rayon::prelude::*;
    use std::time::Instant;

    #[test]
    fn small_drag_preview_keeps_input_for_cpu_fallback() {
        let settings = Settings {
            exposure: 2.,
            ..Default::default()
        };
        let mut pixels = Rgba32FImage::from_pixel(384, 256, Rgba([0.2, 0.4, 0.6, 1.]));
        let original = pixels.clone();
        assert!(!ColorTransform::new(&settings).apply_gpu(&mut pixels, &settings));
        assert_eq!(pixels, original);
    }

    #[test]
    fn explicit_gpu_disable_preserves_input_for_cpu_fallback() {
        if std::env::var("OPENROOM_DISABLE_GPU").as_deref() != Ok("1") {
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "color::gpu::tests::explicit_gpu_disable_preserves_input_for_cpu_fallback",
                ])
                .env("OPENROOM_DISABLE_GPU", "1")
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            return;
        }
        let settings = Settings {
            exposure: 2.,
            ..Default::default()
        };
        let mut pixels = Rgba32FImage::from_pixel(1021, 683, Rgba([0.2, 0.4, 0.6, 0.5]));
        let original = pixels.clone();
        let transform = ColorTransform::new(&settings);
        assert!(transform.gpu_preview(&pixels, &settings).is_none());
        assert!(!transform.apply_gpu(&mut pixels, &settings));
        assert_eq!(pixels, original);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn missing_vulkan_driver_preserves_input_for_cpu_fallback() {
        const NO_DRIVER: &str = "/nonexistent/openroom-no-vulkan-driver.json";
        if std::env::var("VK_ICD_FILENAMES").as_deref() != Ok(NO_DRIVER) {
            // Use a fresh process because the loader and color backend cache device discovery.
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "color::gpu::tests::missing_vulkan_driver_preserves_input_for_cpu_fallback",
                ])
                .env_remove("OPENROOM_DISABLE_GPU")
                .env("VK_ICD_FILENAMES", NO_DRIVER)
                .env("VK_DRIVER_FILES", NO_DRIVER)
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        let settings = Settings::default();
        let mut pixels = Rgba32FImage::from_pixel(512, 512, Rgba([0.1, 0.3, 1.4, 0.5]));
        let original = pixels.clone();
        let transform = ColorTransform::new(&settings);
        assert!(transform.gpu_preview(&pixels, &settings).is_none());
        assert!(!transform.apply_gpu(&mut pixels, &settings));
        assert_eq!(pixels, original);
    }

    #[test]
    #[ignore = "requires a real GPU and a full-resolution allocation"]
    fn gpu_full_resolution_dispatch_covers_rows_and_releases_large_buffers() {
        let settings = Settings {
            exposure: 0.7,
            saturation: 15.,
            vignette: -20.,
            ..Default::default()
        };
        let transform = ColorTransform::new(&settings);
        // Cross multiple 32 MiB Direct3D tiles and the single-axis dispatch limit.
        let (width, height) = (4103, 4093);
        let source = |x: u32, y: u32| {
            Rgba([
                x as f32 / width as f32,
                y as f32 / height as f32,
                0.18,
                (x % 4) as f32 / 3.,
            ])
        };
        let mut pixels = Rgba32FImage::from_fn(width, height, source);
        assert!(transform.apply_gpu(&mut pixels, &settings));
        let count = width * height;
        for i in (0..count).step_by(104729).chain([
            2_097_151,
            2_097_152,
            2_097_153,
            65535 * 256 - 1,
            65535 * 256,
            count - 1,
        ]) {
            let (x, y) = (i % width, i / width);
            let input = source(x, y);
            let expected = transform.apply(
                [input[0], input[1], input[2]],
                &settings,
                (x as f32 + 0.5) / width as f32,
                (y as f32 + 0.5) / height as f32,
            );
            let actual = pixels.get_pixel(x, y);
            for c in 0..3 {
                assert!((actual[c] - expected[c]).abs() <= 0.0002 * expected[c].abs().max(1.));
            }
            assert_eq!(actual[3], input[3]);
        }
        drop(pixels);
        // A small frame after the transient large allocation must still use the GPU.
        let mut preview = Rgba32FImage::from_pixel(1021, 683, source(0, 0));
        assert!(transform.apply_gpu(&mut preview, &settings));
    }

    #[test]
    #[ignore = "requires a real GPU device"]
    fn gpu_mask_selection_and_blending_match_cpu() {
        let input = Rgba32FImage::from_fn(683, 417, |x, y| {
            Rgba([
                x as f32 / 401. - 0.1,
                y as f32 / 416.,
                (x % 7) as f32 / 6.,
                (y % 3) as f32 * 0.5,
            ])
        });
        let crop = [0.17, 0.09, 0.72, 0.84];
        let aspect = 0.67;
        let mut mask: crate::masks::Mask = serde_json::from_value(serde_json::json!({
            "name":"local", "enabled":true, "invert":false, "amount":0.8,
            "adjustments":{"exposure":0.65,"contrast":17,"saturation":15},
            "shapes":[{"kind":"linear","operation":"add","start":[0.2,0.15],"end":[0.75,0.8],
                       "radius":0.6,"feather":0.55,"opacity":0.85,"points":[],
                       "color":[0.5,0.65,0.5],"range":[0.2,0.8]}]
        }))
        .unwrap();
        let local = mask.settings().unwrap();
        let transform = crate::masks::transform(&local);
        for kind in ["linear", "radial", "luminance", "color"] {
            mask.shapes[0].kind = kind.into();
            mask.shapes[0].rotation = 0.61;
            for invert in [false, true] {
                mask.invert = invert;
                let weights = mask.weights(&input, crop, aspect);
                let mut gpu = input.clone();
                assert!(transform.apply_gpu_mask(&mut gpu, &local, &mask, crop, aspect));
                let mut tile = image::imageops::crop_imm(&input, 41, 67, 321, 165).to_image();
                let mut projected = crate::masks::transform(&local);
                projected.preview_view = Some([41, 67, input.width(), input.height()]);
                assert!(projected.apply_gpu_mask(&mut tile, &local, &mask, crop, aspect));
                assert!(
                    tile == image::imageops::crop_imm(&gpu, 41, 67, 321, 165).to_image(),
                    "{kind}"
                );
                for ((source, result), w) in input.pixels().zip(gpu.pixels()).zip(weights) {
                    let rgb = [source[0], source[1], source[2]];
                    let adjusted = transform.apply(rgb, &local, 0., 0.).map(linear);
                    for c in 0..3 {
                        let expected = rgb[c] + (adjusted[c] - rgb[c]) * w;
                        assert!(
                            (result[c] - expected).abs() < 0.00015,
                            "{kind} {invert} {expected} {}",
                            result[c]
                        );
                        if w == 0. {
                            assert_eq!(source[c], result[c]);
                        }
                    }
                    assert_eq!(result[3], source[3]);
                }
            }
        }
        mask.shapes.push(mask.shapes[0].clone());
        let mut unchanged = input.clone();
        assert!(!transform.apply_gpu_mask(&mut unchanged, &local, &mask, crop, aspect));
        assert_eq!(unchanged, input);
    }

    #[test]
    #[ignore = "requires a real GPU device; compares the GPU with the authoritative CPU path"]
    fn gpu_colors_match_cpu_and_measure_transfer_inclusive_cost() {
        let input = Rgba32FImage::from_fn(1021, 683, |x, y| {
            let n = x.wrapping_mul(374761393) ^ y.wrapping_mul(668265263);
            let n = n.wrapping_mul(1274126177);
            Rgba([
                f32::from(n as u8) / 255. * 2. - 0.1,
                f32::from((n >> 8) as u8) / 255.,
                f32::from((n >> 16) as u8) / 255. * 1.5,
                (x % 4) as f32 / 3.,
            ])
        });
        let mut cases = vec![Settings::default()];
        let mut negative = Settings {
            film_base: Some([210, 146, 89]),
            ..Default::default()
        };
        negative.point_curves[0] = vec![[0., 1.], [1., 0.]];
        cases.push(negative);
        for exposure in [-5., 2., 5.] {
            cases.push(Settings {
                exposure,
                contrast: 35.,
                highlights: -70.,
                shadows: 45.,
                whites: 20.,
                blacks: 25.,
                dehaze: 15.,
                saturation: 60.,
                vibrance: 45.,
                ..Default::default()
            });
        }
        let mut complex = Settings {
            temperature: 25.,
            tint: -15.,
            monochrome: true,
            vignette: -65.,
            grain: 40.,
            ..Default::default()
        };
        complex.curves[0] = [0.02, 0.2, 0.55, 0.8, 0.98];
        complex.point_curves[1] = vec![[0., 0.], [0.35, 0.2], [0.7, 0.8], [1., 1.]];
        complex.mixer[0] = [25., -35., 20.];
        complex.mixer[5] = [-40., 30., -20.];
        complex.grading = [
            [30., 35., -15.],
            [180., 20., 10.],
            [275., 50., 20.],
            [90., 5., 2.],
        ];
        cases.push(complex.clone());
        complex.monochrome = false;
        complex.raster_temperature = Some(4300.);
        complex.raster_tint = 20.;
        cases.push(complex);
        for (case, settings) in cases.into_iter().enumerate() {
            for mode in ["linear", "native_raw", "raster"] {
                let transform = match mode {
                    "native_raw" => ColorTransform::for_native_raw(&settings),
                    "raster" => ColorTransform::for_raster(&settings),
                    _ => ColorTransform::new(&settings),
                }
                .with_camera_saturation(1.15);
                let mut gpu = input.clone();
                assert!(
                    transform.apply_gpu(&mut gpu, &settings),
                    "GPU must run, not silently fall back"
                );
                let mut timed_input = input.clone();
                let started = Instant::now();
                assert!(transform.apply_gpu(&mut timed_input, &settings));
                let gpu_ms = started.elapsed().as_secs_f64() * 1000.;
                let mut cpu = input.clone();
                let started = Instant::now();
                cpu.as_mut()
                    .par_chunks_mut(4)
                    .enumerate()
                    .for_each(|(i, pixel)| {
                        let rgb = transform.apply(
                            [pixel[0], pixel[1], pixel[2]],
                            &settings,
                            ((i % 1021) as f32 + 0.5) / 1021.,
                            ((i / 1021) as f32 + 0.5) / 683.,
                        );
                        pixel[..3].copy_from_slice(&rgb);
                    });
                let cpu_ms = started.elapsed().as_secs_f64() * 1000.;
                let mut max_error = 0f32;
                for (i, (actual, expected)) in gpu.as_raw().iter().zip(cpu.as_raw()).enumerate() {
                    if i % 4 == 3 {
                        assert_eq!(actual, expected, "alpha changed");
                    }
                    let error = (actual - expected).abs();
                    max_error = max_error.max(error);
                    assert!(
                        actual.is_finite() && error <= 0.0002 * expected.abs().max(1.),
                        "case {case}, mode {mode}, sample {i}: GPU {actual}, CPU {expected}"
                    );
                }
                let gpu_bytes = crate::preview_pixels(&gpu);
                let cpu_bytes = crate::preview_pixels(&cpu);
                assert!(
                    gpu_bytes
                        .as_raw()
                        .iter()
                        .zip(cpu_bytes.as_raw())
                        .all(|(a, b)| a.abs_diff(*b) <= 1),
                    "8-bit preview differs by more than one level"
                );
                println!(
                    "case={case} mode={mode} cpu_ms={cpu_ms:.2} gpu_ms={gpu_ms:.2} max_float_error={max_error}"
                );
            }
        }
    }
}
