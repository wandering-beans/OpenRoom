//! The pinned engine's C ABI. Sessions stay on their owning worker thread.
use anyhow::{Context, Result, ensure};
use image::Rgba32FImage;
use std::{
    ffi::{CStr, CString, c_char, c_void},
    path::Path,
    ptr::NonNull,
    sync::{Mutex, OnceLock},
};

const MAX_PIXELS: u64 = 120_000_000;
static ENGINE: Mutex<()> = Mutex::new(());
static INITIALIZED: OnceLock<Result<(), String>> = OnceLock::new();

pub const VERSION: &str = "rtengine-5.13-19241791-v5";

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Adjustments {
    pub exposure: f32,
    pub temperature: f32,
    pub tint: f32,
    pub raw_temperature: f32,
    pub raw_tint: f32,
    pub sharpen: f32,
    pub sharpen_radius: f32,
    pub sharpen_detail: f32,
    pub sharpen_masking: f32,
    pub noise_luma: f32,
    pub noise_color: f32,
    pub scale: f32,
    pub ca_auto: u32,
    pub defringe: u32,
    pub ca_red: f32,
    pub ca_blue: f32,
    pub defringe_radius: f32,
    pub defringe_threshold: f32,
    pub lens_profile: u32,
    pub lens_model: [u8; 256],
}
impl Default for Adjustments {
    fn default() -> Self {
        Self {
            exposure: 0.,
            temperature: 0.,
            tint: 0.,
            raw_temperature: 0.,
            raw_tint: 0.,
            sharpen: 0.,
            sharpen_radius: 1.,
            sharpen_detail: 25.,
            sharpen_masking: 0.,
            noise_luma: 0.,
            noise_color: 0.,
            scale: 1.,
            ca_auto: 0,
            defringe: 0,
            ca_red: 0.,
            ca_blue: 0.,
            defringe_radius: 2.,
            defringe_threshold: 13.,
            lens_profile: 0,
            lens_model: [0; 256],
        }
    }
}
#[repr(C)]
#[derive(Default)]
struct Frame {
    width: u32,
    height: u32,
    source_width: u32,
    source_height: u32,
    temperature: f64,
    green: f64,
}
#[cfg_attr(
    target_os = "windows",
    link(name = "openroom_rtengine", kind = "raw-dylib")
)]
unsafe extern "C" {
    fn openroom_rt_set_nef_decoder(
        decoder: unsafe extern "C" fn(*const c_char, usize, *mut u16, u32, u32) -> i32,
    );
    fn openroom_rt_init(data: *const c_char, cache: *const c_char) -> i32;
    fn openroom_rt_set_preview_limits(threads: i32, keep_wb: i32);
    fn openroom_rt_open(
        source: *const c_char,
        rgba: *const f32,
        width: u32,
        height: u32,
        bound: u32,
    ) -> *mut c_void;
    fn openroom_rt_reopen(session: *mut c_void, bound: u32) -> *mut c_void;
    fn openroom_rt_source_size(session: *mut c_void, width: *mut u32, height: *mut u32);
    fn openroom_rt_render_view(
        session: *mut c_void, adjustments: *const Adjustments, bound: u32,
        region: *const u32, frame: *mut Frame,
    ) -> i32;
    fn openroom_rt_copy_view(session: *mut c_void, pixels: *mut f32, count: usize, width: u32, height: u32) -> i32;
    fn openroom_rt_close(session: *mut c_void);
    fn openroom_rt_camera(session: *mut c_void) -> *const c_char;
    fn openroom_rt_camera_matched(session: *mut c_void) -> i32;
    fn openroom_rt_auto_ca_supported(session: *mut c_void) -> i32;
    fn openroom_rt_lens_candidate(session: *mut c_void, index: usize, flags: *mut u32) -> *const c_char;
    fn openroom_rt_error() -> *const c_char;
    fn openroom_rt_raster_temperature(source: *const c_char) -> f64;
}

fn error() -> anyhow::Error {
    // The bridge owns a null-terminated, thread-local error string until the next call.
    anyhow::anyhow!(
        "rtengine: {}",
        unsafe { CStr::from_ptr(openroom_rt_error()) }.to_string_lossy()
    )
}
pub fn init() -> Result<()> {
    INITIALIZED
        .get_or_init(|| initialize().map_err(|error| error.to_string()))
        .as_ref()
        .map_err(|error| anyhow::anyhow!("{error}"))
        .copied()
}

/// Update a worker's preview limits between import and editor requests.
pub fn set_preview_limits(threads: usize, keep_wb: bool) -> Result<()> {
    init()?;
    let _guard = ENGINE.lock().map_err(|_| anyhow::anyhow!("rtengine session failed"))?;
    // SAFETY: This only changes process-wide preview limits, between native calls.
    unsafe { openroom_rt_set_preview_limits(threads.try_into()?, keep_wb.into()) };
    Ok(())
}

pub fn raster_temperature(source: &Path) -> Result<Option<f32>> {
    ensure!(
        std::fs::metadata(source)?.len() <= 1024 * 1024 * 1024,
        "Metadata input exceeds 1 GiB"
    );
    init()?;
    let _guard = ENGINE
        .lock()
        .map_err(|_| anyhow::anyhow!("rtengine metadata failed"))?;
    let path = CString::new(source.to_str().context("Invalid metadata path")?)?;
    let kelvin = unsafe { openroom_rt_raster_temperature(path.as_ptr()) } as f32;
    Ok((kelvin.is_finite() && (2000. ..=60000.).contains(&kelvin)).then_some(kelvin))
}

// The native loader lends us the NEF and a separate width*height output buffer for this call.
unsafe extern "C" fn decode_nef_he(
    data: *const c_char,
    len: usize,
    output: *mut u16,
    width: u32,
    height: u32,
) -> i32 {
    let count = u64::from(width) * u64::from(height);
    if data.is_null()
        || output.is_null()
        || !(1..=MAX_PIXELS).contains(&count)
        || !(1..=1024 * 1024 * 1024).contains(&len)
    {
        return 0;
    }
    std::panic::catch_unwind(|| {
        let bytes = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), len) };
        let Ok(info) = ticoraw::inspect_nef(bytes) else {
            return 0;
        };
        if info.codec != ticoraw::RawCodec::TicoRaw
            || (info.width, info.height) != (width as usize, height as usize)
        {
            return 0;
        }
        let Ok(raw) = ticoraw::decode_nef(bytes) else {
            return 0;
        };
        let image = raw.image;
        if (image.width, image.height) != (info.width, info.height)
            || image.pixels.len() != count as usize
        {
            return 0;
        }
        unsafe { std::ptr::copy_nonoverlapping(image.pixels.as_ptr(), output, image.pixels.len()) };
        1
    })
    .unwrap_or(0)
}

fn initialize() -> Result<()> {
    let _guard = ENGINE
        .lock()
        .map_err(|_| anyhow::anyhow!("rtengine initialization failed"))?;
    let executable = std::env::current_exe()?;
    let bundled = executable
        .parent()
        .context("Missing executable directory")?
        .join(if cfg!(target_os = "windows") {
            "rtengine"
        } else if cfg!(target_os = "linux") {
            "../share/openroom/rtengine"
        } else {
            "../Resources/rtengine"
        });
    let data = if bundled.is_dir() {
        bundled
    } else {
        Path::new(env!("OPENROOM_RTENGINE_DATA")).to_path_buf()
    };
    ensure!(
        data.join("camconst.json").is_file(),
        "rtengine camera data are missing"
    );
    let data = CString::new(data.to_str().context("Invalid rtengine data path")?)?;
    let cache = CString::new(
        std::env::temp_dir()
            .to_str()
            .context("Invalid temporary directory")?,
    )?;
    // Called once by the serialized owner before opening any native session.
    ensure!(
        unsafe { openroom_rt_init(data.as_ptr(), cache.as_ptr()) } == 0,
        "{}",
        error()
    );
    unsafe { openroom_rt_set_nef_decoder(decode_nef_he) };
    Ok(())
}

pub struct Session {
    handle: NonNull<c_void>,
    bound: u32,
    source_size: (u32, u32),
}
// Native sessions have no thread affinity. All engine calls, including
// destruction, are serialized and finish their image work before returning.
unsafe impl Send for Session {}
pub struct Rendered {
    pub pixels: Rgba32FImage,
    pub source_width: u32,
    pub source_height: u32,
    pub temperature: f32,
    pub green: f32,
    pub camera: String,
    pub camera_matched: bool,
    pub auto_ca_supported: bool,
    pub lens_profiles: Vec<(String, u32)>,
}
// Reduce a block at a time so the compiler can validate several samples per instruction.
fn finite_samples(samples: &[f32]) -> bool {
    samples.chunks(256).all(|block| {
        block.iter().fold(true, |finite, value| finite & value.is_finite())
    })
}

impl Session {
    pub fn open(source: &Path, pixels: Option<&Rgba32FImage>, bound: u32) -> Result<Self> {
        init()?;
        let _guard = ENGINE
            .lock()
            .map_err(|_| anyhow::anyhow!("rtengine session failed"))?;
        ensure!(
            bound == 0 || bound <= 4096,
            "Invalid rtengine preview bound"
        );
        let source = CString::new(source.to_str().context("Invalid photo path")?)?;
        let (pointer, width, height) = pixels.map_or((std::ptr::null(), 0, 0), |p| {
            (p.as_raw().as_ptr(), p.width(), p.height())
        });
        if let Some(pixels) = pixels {
            ensure!(
                width > 0 && height > 0 && u64::from(width) * u64::from(height) <= MAX_PIXELS,
                "Invalid native image dimensions"
            );
            ensure!(
                finite_samples(pixels.as_raw()),
                "Invalid native image samples"
            );
        }
        // The bridge copies raster samples synchronously and retains no Rust pointers.
        let handle = NonNull::new(unsafe {
            openroom_rt_open(source.as_ptr(), pointer, width, height, bound)
        })
        .ok_or_else(error)?;
        let mut source_size = (0, 0);
        // The engine has already validated the oriented dimensions on open.
        unsafe { openroom_rt_source_size(handle.as_ptr(), &mut source_size.0, &mut source_size.1) };
        Ok(Self { handle, bound, source_size })
    }
    pub fn source_size(&self) -> (u32, u32) {
        self.source_size
    }
    /// Start another view over the shared decoded RAW (0 is full size).
    pub fn at_preview_size(&mut self, bound: u32) -> Result<Self> {
        ensure!(bound <= 4096, "Invalid preview size");
        let _guard = ENGINE
            .lock()
            .map_err(|_| anyhow::anyhow!("rtengine session failed"))?;
        let handle = NonNull::new(unsafe { openroom_rt_reopen(self.handle.as_ptr(), bound) })
            .ok_or_else(error)?;
        Ok(Self { handle, bound, source_size: self.source_size })
    }

    pub fn render(&mut self, adjustments: &Adjustments) -> Result<Rendered> {
        self.render_view(adjustments, self.bound, None)
    }

    /// Reproject the current demosaic. Regions are in full-size, oriented sensor coordinates.
    pub fn render_view(&mut self, adjustments: &Adjustments, bound: u32, region: Option<[u32; 4]>) -> Result<Rendered> {
        self.render_frame(adjustments, bound, region, false)
    }

    /// Fit while copying when both axes permit a streaming Lanczos reduction.
    /// Other shapes retain the original grid for the caller's general resizer.
    pub fn render_preview(&mut self, adjustments: &Adjustments, bound: u32, region: Option<[u32; 4]>) -> Result<Rendered> {
        self.render_frame(adjustments, bound, region, true)
    }

    fn render_frame(&mut self, adjustments: &Adjustments, bound: u32, region: Option<[u32; 4]>, fit: bool) -> Result<Rendered> {
        ensure!(bound <= 4096 && (region.is_none() || matches!(bound, 0 | 384)), "Invalid RAW preview view");
        let _guard = ENGINE
            .lock()
            .map_err(|_| anyhow::anyhow!("rtengine session failed"))?;
        ensure!(
            [
                adjustments.exposure,
                adjustments.temperature,
                adjustments.tint,
                adjustments.raw_temperature,
                adjustments.raw_tint,
                adjustments.sharpen,
                adjustments.sharpen_radius,
                adjustments.sharpen_detail,
                adjustments.sharpen_masking,
                adjustments.noise_luma,
                adjustments.noise_color,
                adjustments.scale
            ]
            .iter()
            .all(|v| v.is_finite()),
            "Invalid rtengine adjustments"
        );
        ensure!(
            (-5. ..=5.).contains(&adjustments.exposure) && (0. ..=1.).contains(&adjustments.scale),
            "Invalid native exposure or scale"
        );
        let mut frame = Frame::default();
        ensure!(
            adjustments.ca_auto <= 1
                && adjustments.defringe <= 1
                && (-100. ..=100.).contains(&adjustments.ca_red)
                && (-100. ..=100.).contains(&adjustments.ca_blue)
                && (0.5..=5.).contains(&adjustments.defringe_radius)
                && (0. ..=100.).contains(&adjustments.defringe_threshold)
                && adjustments.lens_profile <= 1 && adjustments.lens_model.contains(&0),
            "Invalid native lens corrections"
        );
        // Frame data remain bridge-owned until the next render or session destruction.
        let status = unsafe {
            openroom_rt_render_view(self.handle.as_ptr(), adjustments, bound,
                region.as_ref().map_or(std::ptr::null(), |rect| rect.as_ptr()), &mut frame)
        };
        ensure!(status == 0, "{}", error());
        ensure!(
            frame.width > 0
                && frame.height > 0
                && (frame.source_width, frame.source_height) == self.source_size
                && u64::from(frame.width) * u64::from(frame.height) <= MAX_PIXELS,
            "Invalid rtengine output dimensions"
        );
        let mut resize = (0, 0);
        let edge = frame.width.max(frame.height);
        if fit && bound != 0 && edge > bound {
            let ratio = bound as f64 / edge as f64;
            let w = (frame.width as f64 * ratio).round().max(1.) as u32;
            let h = (frame.height as f64 * ratio).round().max(1.) as u32;
            if w < frame.width && h < frame.height && frame.width <= w * 2 && frame.height <= h * 2 {
                resize = (w, h);
                frame.width = w;
                frame.height = h;
            }
        }
        // Avoid zeroing up to 1.92 GB immediately before the engine overwrites it.
        let count = frame.width as usize * frame.height as usize * 4;
        let mut samples = Vec::<f32>::new();
        // Reserve the final 16 KiB page so Metal can borrow odd-sized tiles too.
        // The image length and copy count still exclude all padding.
        let capacity = if cfg!(target_os = "macos") { count.next_multiple_of(4096) } else { count };
        samples.try_reserve_exact(capacity).context("Cannot allocate rtengine image")?;
        // SAFETY: The engine mutex keeps the validated frame alive. openroom_rt_copy_view
        // checks the count and writes all four channels of every pixel on success.
        // On failure the vector still has length zero.
        unsafe {
            ensure!(openroom_rt_copy_view(self.handle.as_ptr(), samples.as_mut_ptr(), count, resize.0, resize.1) == 0, "{}", error());
            samples.set_len(count);
        }
        ensure!(
            finite_samples(&samples),
            "rtengine returned invalid floating-point samples"
        );
        let pixels = Rgba32FImage::from_raw(frame.width, frame.height, samples)
            .context("Invalid rtengine image")?;
        // Camera text is session-owned and copied before the next native call.
        let camera = unsafe { CStr::from_ptr(openroom_rt_camera(self.handle.as_ptr())) }
            .to_string_lossy()
            .into_owned();
        let mut lens_profiles = Vec::new();
        loop {
            let mut flags = 0;
            let name = unsafe { openroom_rt_lens_candidate(self.handle.as_ptr(), lens_profiles.len(), &mut flags) };
            if name.is_null() { break; }
            lens_profiles.push((unsafe { CStr::from_ptr(name) }.to_string_lossy().into_owned(), flags));
        }
        Ok(Rendered {
            lens_profiles,
            auto_ca_supported: unsafe { openroom_rt_auto_ca_supported(self.handle.as_ptr()) } != 0,
            pixels,
            source_width: frame.source_width,
            source_height: frame.source_height,
            temperature: frame.temperature as f32,
            green: frame.green as f32,
            camera,
            camera_matched: unsafe { openroom_rt_camera_matched(self.handle.as_ptr()) } != 0,
        })
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _guard = ENGINE.lock().unwrap_or_else(|error| error.into_inner());
        // The session cannot outlive, or be used concurrently with, its owner thread.
        unsafe { openroom_rt_close(self.handle.as_ptr()) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejected_nef_does_not_write_partial_samples() {
        let truncated = b"II*\0\x08\0\0\0";
        let mut samples = [123_u16; 4];
        for (width, height) in [(2, 2), (0, 0), (u32::MAX, u32::MAX)] {
            let decoded = unsafe {
                decode_nef_he(
                    truncated.as_ptr().cast(),
                    truncated.len(),
                    samples.as_mut_ptr(),
                    width,
                    height,
                )
            };
            assert_eq!(decoded, 0);
            assert_eq!(samples, [123; 4]);
        }
    }

    #[test]
    #[ignore = "set AE_Z8_SAMPLES to the directory containing raw.pixls.us 6616/6617/6618.NEF"]
    fn z8_high_efficiency_and_lossless_keep_the_raw_develop_path() {
        use ticoraw::NikonCompression::{HighEfficiency, HighEfficiencyStar, Lossless};

        let dir = std::path::PathBuf::from(std::env::var_os("AE_Z8_SAMPLES").unwrap());
        for (name, mode) in [
            ("6616.NEF", HighEfficiency),
            ("6617.NEF", Lossless),
            ("6618.NEF", HighEfficiencyStar),
        ] {
            let source = dir.join(name);
            let info = ticoraw::inspect_nef(&std::fs::read(&source).unwrap()).unwrap();
            assert_eq!(info.compression, Some(mode), "{name}");
            let mut session = Session::open(&source, None, 384).unwrap();
            assert_eq!(session.source_size(), (8272, 5512), "{name}");
            let preview = session.render(&Adjustments::default()).unwrap();
            assert!(preview.auto_ca_supported, "{name}");
            assert!(preview.camera.contains("Z 8"), "{}", preview.camera);
            assert!(preview.temperature > 0. && preview.green > 0.);
            let mean = |pixels: &Rgba32FImage| {
                pixels.pixels().map(|p| p[1] as f64).sum::<f64>() / pixels.pixels().len() as f64
            };
            let adjusted = session
                .render(&Adjustments {
                    exposure: 1.,
                    ..Default::default()
                })
                .unwrap();
            let before = mean(&preview.pixels);
            assert!(before > 0. && mean(&adjusted.pixels) > before, "{name}");
        }
    }

    #[test]
    fn validates_every_native_sample_including_the_last_partial_block() {
        let mut samples = [f32::MAX; 513];
        assert!(finite_samples(&samples));
        for (i, value) in [(0, f32::NAN), (255, f32::INFINITY), (256, f32::NEG_INFINITY), (512, f32::NAN)] {
            samples[i] = value;
            assert!(!finite_samples(&samples));
            samples[i] = 0.;
        }
    }

    #[test]
    fn lens_corrections_reduce_channel_misalignment_and_fringe_chroma() {
        fn chroma(pixels: &Rgba32FImage) -> f32 {
            pixels
                .enumerate_pixels()
                .filter(|(x, y, _)| {
                    *x > 8 && *y > 8 && *x + 9 < pixels.width() && *y + 9 < pixels.height()
                })
                .map(|(_, _, p)| (p[0] - p[1]).abs() + (p[2] - p[1]).abs())
                .sum()
        }
        let pattern = |x: f32, y: f32| 0.5 + 0.4 * (x * 0.12).sin() * (y * 0.12).cos();
        let shifted = Rgba32FImage::from_fn(512, 384, |x, y| {
            let (x, y) = (x as f32 - 255.5, y as f32 - 191.5);
            image::Rgba([
                pattern(x / 1.004, y / 1.004),
                pattern(x, y),
                pattern(x / 0.996, y / 0.996),
                1.,
            ])
        });
        let mut session =
            Session::open(Path::new("lens-shift-fixture"), Some(&shifted), 512).unwrap();
        let original = session.render(&Adjustments::default()).unwrap();
        assert!(!original.auto_ca_supported);
        let corrected = session
            .render(&Adjustments {
                ca_red: 80.,
                ca_blue: -80.,
                ..Default::default()
            })
            .unwrap();
        assert!(chroma(&corrected.pixels) < chroma(&original.pixels) * 0.3);
        assert_eq!(
            session.render(&Adjustments::default()).unwrap().pixels,
            original.pixels
        );

        let fringe = Rgba32FImage::from_fn(96, 64, |x, y| {
            let grey = if x < 48 { 0.1 } else { 0.8 };
            image::Rgba(if (46..=48).contains(&x) && (12..52).contains(&y) {
                [0.7, 0.15, 0.7, 1.]
            } else {
                [grey, grey, grey, 1.]
            })
        });
        let mut session =
            Session::open(Path::new("lens-fringe-fixture"), Some(&fringe), 96).unwrap();
        let original = session.render(&Adjustments::default()).unwrap();
        let corrected = session
            .render(&Adjustments {
                defringe: 1,
                ..Default::default()
            })
            .unwrap();
        assert!(chroma(&corrected.pixels) < chroma(&original.pixels) * 0.8);
        assert_eq!(
            session.render(&Adjustments::default()).unwrap().pixels,
            original.pixels
        );
        for settings in [
            Adjustments {
                ca_red: 101.,
                ..Default::default()
            },
            Adjustments {
                defringe_radius: f32::NAN,
                ..Default::default()
            },
        ] {
            assert!(session.render(&settings).is_err());
        }
    }
    #[test]
    fn cached_denoising_matches_fresh_sessions_after_detail_and_white_balance_changes() {
        let pixels = Rgba32FImage::from_fn(96, 64, |x, y| {
            let noise = ((x * 73 + y * 37) % 101) as f32 / 300.;
            image::Rgba([x as f32 / 100. + noise, y as f32 / 80., noise, 1.])
        });
        let source = Path::new("native-detail-cache");
        let base = Adjustments {
            sharpen: 40.,
            noise_luma: 15.,
            noise_color: 10.,
            ..Default::default()
        };
        let mut cached = Session::open(source, Some(&pixels), 96).unwrap();
        for settings in [
            base,
            Adjustments {
                ca_red: 80.,
                ca_blue: -60.,
                ..base
            },
            Adjustments {
                defringe: 1,
                ..base
            },
            Adjustments {
                defringe: 1,
                defringe_radius: 4.,
                defringe_threshold: 30.,
                ..base
            },
            base,
            Adjustments {
                sharpen: 70.,
                ..base
            },
            Adjustments {
                sharpen_radius: 2.,
                sharpen_masking: 25.,
                ..base
            },
            Adjustments {
                noise_luma: 25.,
                ..base
            },
            Adjustments {
                noise_color: 30.,
                ..base
            },
            Adjustments {
                temperature: 20.,
                tint: -10.,
                ..base
            },
            Adjustments {
                exposure: -1.,
                ..base
            },
            Adjustments {
                sharpen: 0.,
                ..base
            },
            Adjustments::default(),
            base,
        ] {
            let actual = cached.render(&settings).unwrap().pixels;
            let mut fresh = Session::open(source, Some(&pixels), 96).unwrap();
            assert_eq!(
                actual,
                fresh.render(&settings).unwrap().pixels,
                "stale detail cache: {settings:?}"
            );
        }
    }

    #[test]
    #[ignore = "requires AE_RAW_PHOTO with a matching Lensfun profile"]
    fn lens_profile_switch_is_reversible() {
        let source = std::path::PathBuf::from(std::env::var_os("AE_RAW_PHOTO").unwrap());
        let mut session = Session::open(&source, None, 1600).unwrap();
        let original = session.render(&Adjustments::default()).unwrap();
        assert_eq!(original.lens_profiles.len(), 1);
        let automatic = Adjustments { lens_profile: 1, ..Default::default() };
        let corrected = session.render(&automatic).unwrap().pixels;
        assert!(original.pixels != corrected);
        assert!(session.render(&automatic).unwrap().pixels == corrected);
        let mut manual = automatic;
        let model = original.lens_profiles[0].0.as_bytes();
        manual.lens_model[..model.len()].copy_from_slice(model);
        assert!(session.render(&manual).unwrap().pixels == corrected);
        manual.lens_model[0] = b'?';
        assert!(session.render(&manual).unwrap().pixels == original.pixels);
        assert!(session.render(&Adjustments::default()).unwrap().pixels == original.pixels);

        let mut small = session.at_preview_size(384).unwrap();
        drop(session);
        let shared = small.render(&automatic).unwrap();
        let mut fresh = Session::open(&source, None, 384).unwrap();
        let reference = fresh.render(&automatic).unwrap();
        assert_eq!(shared.lens_profiles, original.lens_profiles);
        assert!(shared.pixels == reference.pixels);

        let detail = Adjustments { sharpen: 45., noise_luma: 12., ..automatic };
        let corrected_detail = small.render(&detail).unwrap().pixels;
        let off = Adjustments { lens_profile: 0, ..detail };
        let mut reference_off = Session::open(&source, None, 384).unwrap();
        assert!(small.render(&off).unwrap().pixels == reference_off.render(&off).unwrap().pixels);
        assert!(small.render(&detail).unwrap().pixels == corrected_detail);
        drop(reference_off);
        drop(fresh);

        // The draft's vignette correction belongs to the mosaic. Keep it exactly
        // once when the lens matches and discard it when the lens changes.
        let mut display = small.at_preview_size(1600).unwrap();
        assert!(display.render(&automatic).unwrap().pixels == corrected);
        let mut draft = display.at_preview_size(384).unwrap();
        draft.render(&automatic).unwrap();
        let mut uncorrected = draft.at_preview_size(1600).unwrap();
        assert!(uncorrected.render(&Adjustments::default()).unwrap().pixels == original.pixels);
    }

    #[test]
    #[ignore = "requires AE_RAW_PHOTO pointing to a supported RAW"]
    fn exposure_after_border_requests_matches_an_uninterrupted_view() {
        let source = std::path::PathBuf::from(std::env::var_os("AE_RAW_PHOTO").unwrap());
        let mut zoom = Session::open(&source, None, 1600).unwrap();
        let mut reference = Session::open(&source, None, 1600).unwrap();
        let center = [400,300,900,700];
        for lens_profile in [1,0] {
            let original = Adjustments { lens_profile, ..Default::default() };
            for edit in [
                Adjustments { exposure: 0.75, ..original },
                Adjustments { raw_temperature: 4540., raw_tint: 12., ..original },
                Adjustments { ca_blue: -4., exposure: -1., ..original },
                Adjustments { lens_profile: 1-lens_profile, ..original },
            ] {
                for rect in [center, [1298,300,386,700], [400,998,1284,130], [16,300,386,828]] {
                    zoom.render_view(&original, 0, Some(rect)).unwrap();
                }
                // A pan prefetch must not change the first frame of a drag.
                reference.render_view(&original, 0, Some(center)).unwrap();
                let draft = zoom.render_view(&edit, 384, Some(center)).unwrap();
                let expected = reference.render_view(&edit, 384, Some(center)).unwrap();
                assert!(draft.pixels == expected.pixels, "different zoom draft after prefetch with {edit:?}");
                for rect in [center, [528,413,407,215]] {
                    let actual = zoom.render_view(&edit, 0, Some(rect)).unwrap();
                    let expected = reference.render_view(&edit, 0, Some(rect)).unwrap();
                    assert!(actual.pixels == expected.pixels, "stale zoom pixels at {rect:?} with {edit:?}");
                }
            }
        }
    }

    #[test]
    #[ignore = "requires AE_RAW_PHOTO with a matching Lensfun distortion or CA profile"]
    fn fit_exposure_after_zoom_matches_uninterrupted_edits() {
        let source = std::path::PathBuf::from(std::env::var_os("AE_RAW_PHOTO").unwrap());
        let mut zoom = Session::open(&source, None, 1600).unwrap();
        let mut reference = Session::open(&source, None, 1600).unwrap();
        let auto = Adjustments { lens_profile: 1, ..Default::default() };
        let rect = Some([92, 75, 511, 347]);
        assert!(zoom.render(&auto).unwrap().lens_profiles.iter().any(|(_, flags)| flags & 3 != 0));
        for (bound, edit) in [
            (1600, Adjustments { exposure: 0.3, ..auto }),
            (1600, Adjustments { exposure: -1.1, ..auto }),
            (2048, Adjustments { exposure: -0.5, ..auto }),
            (1600, Adjustments { raw_temperature: 4300., ..auto }),
            (1600, Adjustments { ca_red: 6., ..auto }),
            (1600, Adjustments { lens_profile: 0, ..auto }),
        ] {
            zoom.render_view(&edit, 0, rect).unwrap();
            zoom.render_view(&edit, 384, None).unwrap();
            let frame = zoom.render_view(&edit, bound, None).unwrap();
            let expected = reference.render_view(&edit, bound, None).unwrap();
            check_pixels(&frame.pixels, &expected.pixels, bound, &edit);
        }
    }

    fn check_pixels(actual: &Rgba32FImage, expected: &Rgba32FImage, bound: u32, edit: &Adjustments) {
        assert_eq!(actual.dimensions(), expected.dimensions());
        if actual == expected {
            return;
        }
        let mut count = 0;
        let mut max_delta = 0.0_f32;
        let mut first = None;
        for (i, (&a, &b)) in actual.as_raw().iter().zip(expected.as_raw()).enumerate() {
            if a != b {
                count += 1;
                max_delta = max_delta.max((a - b).abs());
                first.get_or_insert((i, a, b));
            }
        }
        panic!("{bound}px, {count} different samples, max delta {max_delta}, first {first:?}, EV {}, WB {}, CA {}, lens {}",
            edit.exposure, edit.raw_temperature, edit.ca_red, edit.lens_profile);
    }

    #[test]
    #[ignore = "requires a large AE_RAW_PHOTO with a Lensfun distortion or CA profile"]
    fn zoom_wb_drafts_and_deferred_overviews_match_whole_projection() {
        let source = std::path::PathBuf::from(std::env::var_os("AE_RAW_PHOTO").unwrap());
        let mut zoom = Session::open(&source, None, 1600).unwrap();
        let mut reference = Session::open(&source, None, 1600).unwrap();
        let (width, height) = zoom.source_size();
        let edge = width.max(height);
        let auto = Adjustments { lens_profile: 1, ..Default::default() };
        assert!(zoom.render(&auto).unwrap().lens_profiles.iter().any(|(_, flags)| flags & 3 != 0));
        for (rect @ [x, y, w, h], temperature, ca_red) in [
            ([0u32, 0, 511, 347], 4200., 0.),
            ([123, 173, 1588, 979], 5000., 0.),
            ([967, 749, 2922, 1704], 5900., 4.),
        ] {
            let skip = w.max(h).div_ceil(384).max(edge.div_ceil(1600));
            let edit = Adjustments { raw_temperature: temperature, ca_red, exposure: -0.5, ..auto };
            let expected = reference.render_view(&edit, edge / skip, None).unwrap().pixels;
            let tile = image::imageops::crop_imm(&expected, x / skip, y / skip, w.div_ceil(skip), h.div_ceil(skip));
            let draft = zoom.render_view(&edit, 384, Some(rect)).unwrap();
            assert!(draft.pixels == tile.to_image(), "WB draft differs at {rect:?}");
            zoom.render_view(&edit, 0, Some(rect)).unwrap();
            let overview = zoom.render_view(&edit, 384, None).unwrap();
            assert!(overview.pixels == reference.render_view(&edit, 384, None).unwrap().pixels,
                "WB overview differs after releasing at {rect:?}");
        }
    }

    #[test]
    #[ignore = "requires a large AE_RAW_PHOTO with a Lensfun distortion profile"]
    fn high_resolution_wb_across_fit_grids_matches_uncached_pixels() {
        let source = std::path::PathBuf::from(std::env::var_os("AE_RAW_PHOTO").unwrap());
        let mut session = Session::open(&source, None, 1600).unwrap();
        let auto = Adjustments { lens_profile: 1, ..Default::default() };
        let frame = session.render(&auto).unwrap();
        assert!(frame.lens_profiles.iter().any(|(_, flags)| flags & 1 != 0));
        // On a GFX100 II these switch between 4, 3 and 2 sensor pixels per axis.
        for bound in [2560, 3840, 4096, 3840] {
            let warm = Adjustments { raw_temperature: 4400., ..auto };
            let edit = Adjustments { raw_temperature: 5300., raw_tint: 7., ..auto };
            session.render_preview(&warm, bound, None).unwrap();
            session.render_preview(&edit, 384, None).unwrap();
            let actual = session.render_preview(&edit, bound, None).unwrap();
            let mut fresh = Session::open(&source, None, bound).unwrap();
            let expected = fresh.render_preview(&edit, bound, None).unwrap();
            check_pixels(&actual.pixels, &expected.pixels, bound, &edit);
        }
    }

    #[test]
    #[ignore = "requires AE_RAW_PHOTO with a matching Lensfun distortion or CA profile"]
    fn cached_lens_coordinates_match_fresh_fit_and_moved_tiles() {
        let source = std::path::PathBuf::from(std::env::var_os("AE_RAW_PHOTO").unwrap());
        let mut session = Session::open(&source, None, 1600).unwrap();
        let auto = Adjustments { lens_profile: 1, ..Default::default() };
        let frame = session.render(&auto).unwrap();
        assert!(frame.lens_profiles.iter().any(|(_, flags)| flags & 3 != 0));
        for region in [None, Some([64, 70, 511, 347]), Some([205, 306, 511, 347])] {
            let bound = if region.is_some() { 0 } else { 1600 };
            let mut reference = Session::open(&source, None, bound).unwrap();
            for temperature in [4300., 5000., 6100., 4300.] {
                let edit = Adjustments { raw_temperature: temperature, ..auto };
                let actual = session.render_view(&edit, bound, region).unwrap();
                // Move to a different geometry before each reference to force a new map.
                reference.render_view(&edit, 0, Some([0, 0, 32, 32])).unwrap();
                let expected = reference.render_view(&edit, bound, region).unwrap();
                check_pixels(&actual.pixels, &expected.pixels, bound, &edit);
                if region.is_none() {
                    // Alternate fit and WB drafts. A new display session has neither map.
                    let draft = Adjustments { raw_temperature: temperature + 100., ..auto };
                    let actual = session.render_view(&draft, 384, None).unwrap();
                    let mut fresh = Session::open(&source, None, 1600).unwrap();
                    let expected = fresh.render_view(&draft, 384, None).unwrap();
                    check_pixels(&actual.pixels, &expected.pixels, 384, &draft);
                }
            }
        }
    }

    #[test]
    #[ignore = "requires AE_RAW_PHOTO with a Lensfun lateral CA profile"]
    fn batched_lens_interpolation_matches_scalar_strips() {
        let source = std::path::PathBuf::from(std::env::var_os("AE_RAW_PHOTO").unwrap());
        let mut session = Session::open(&source, None, 0).unwrap();
        // A strip rendered by the same session can be a slice of the cached wide result.
        let mut scalar = Session::open(&source, None, 0).unwrap();
        let (w, h) = session.source_size();
        assert!(w >= 63 && h >= 127);
        for (x, y, lens_profile) in [(0, 0, 1), (w / 2 - 31, h / 2 - 63, 1), (w - 63, h - 127, 1),
                                      (w / 2 - 31, h / 2 - 63, 0)] {
            // Exercise first use, map construction and reuse. Three-pixel tiles
            // cannot enter the four-pixel sampler or the four-pixel tone curve.
            let rect = Some([x, y, 63, 127]);
            let mut edit = Adjustments { lens_profile, ..Default::default() };
            for temperature in [4200., 5100.] {
                edit.raw_temperature = temperature;
                session.render_view(&edit, 0, rect).unwrap();
            }
            edit.raw_temperature = 6300.;
            let wide = session.render_view(&edit, 0, rect).unwrap();
            assert!(wide.lens_profiles.iter().any(|(_, flags)| flags & 2 != 0));
            for dx in (0..63).step_by(3) {
                let strip = scalar.render_view(&edit, 0, Some([x + dx, y, 3, 127])).unwrap();
                for (u, v, pixel) in strip.pixels.enumerate_pixels() {
                    assert_eq!(pixel, wide.pixels.get_pixel(dx + u, v), "at {}, {}", x + dx + u, y + v);
                }
            }
        }
    }

    #[test]
    #[ignore = "requires AE_RAW_PHOTO with a matching Lensfun distortion or CA profile"]
    fn fit_geometry_survives_detail_edits_but_invalidates_with_the_lens_and_wb() {
        let source = std::path::PathBuf::from(std::env::var_os("AE_RAW_PHOTO").unwrap());
        let mut preview = Session::open(&source, None, 1600).unwrap();
        let mut reference = Session::open(&source, None, 1600).unwrap();
        let auto = Adjustments { lens_profile: 1, ..Default::default() };
        assert!(preview.render(&auto).unwrap().lens_profiles.iter().any(|(_, flags)| flags & 3 != 0));
        for (bound, edit) in [
            (1600, Adjustments { sharpen: 42., ..auto }),
            (1600, Adjustments { sharpen: 0., sharpen_radius: 1.7, ..auto }),
            (1600, Adjustments { noise_color: 16., ..auto }),
            (1600, Adjustments { defringe: 1, ..auto }),
            (2048, Adjustments { sharpen: 45., ca_red: 6., ..auto }),
            (2048, Adjustments { noise_luma: 12., ca_blue: -4., ..auto }),
            (2048, Adjustments { raw_temperature: 4700., noise_luma: 12., ..auto }),
            (2048, Adjustments { lens_profile: 0, ..auto }),
            (1600, auto),
        ] {
            // Flush the reference projection by switching its sensor temperature.
            reference.render_view(&Adjustments { raw_temperature: 3600., ..auto }, 384, None).unwrap();
            let expected = reference.render_view(&edit, bound, None).unwrap();
            let actual = preview.render_view(&edit, bound, None).unwrap();
            check_pixels(&actual.pixels, &expected.pixels, bound, &edit);
            preview.render_view(&edit, 384, None).unwrap();
        }
    }

    #[test]
    #[ignore = "requires a large AE_RAW_PHOTO and memory for a full-frame denoise reference"]
    fn denoise_tiles_match_full_frame_at_overlaps_edges_and_after_panning() {
        let source = std::path::PathBuf::from(std::env::var_os("AE_RAW_PHOTO").unwrap());
        let mut preview = Session::open(&source, None, 1600).unwrap();
        let (w, h) = preview.source_size();
        assert!(w >= 2500 && h >= 2100);
        let mut reference = Session::open(&source, None, 0).unwrap();
        let center = [w / 2 - 535, h / 2 - 521, 1071, 1043];
        for edit in [
            Adjustments { lens_profile: 1, noise_luma: 20., ..Default::default() },
            Adjustments { noise_color: 15., ..Default::default() },
            Adjustments { lens_profile: 1, noise_luma: 9., noise_color: 7., ca_red: 6.,
                          raw_temperature: 5500., ..Default::default() },
        ] {
            let full = reference.render(&edit).unwrap().pixels;
            for rect @ [x, y, width, height] in [
                center, [w / 2, h / 2, 7, 1], [w / 2 + 536, h / 2 - 521, 32, 1043],
                [0, 0, 301, 177], [w - 311, h - 199, 311, 199],
                [0, h - 181, 317, 181], [w - 291, 0, 291, 183], center,
            ] {
                let frame = preview.render_view(&edit, 0, Some(rect)).unwrap();
                let expected = image::imageops::crop_imm(&full, x, y, width, height).to_image();
                check_pixels(&frame.pixels, &expected, 0, &edit);
            }
            let far = Some([0, 0, 779, 487]);
            let draft = preview.render_view(&edit, 384, far).unwrap();
            let expected = reference.render_view(&edit, 384, far).unwrap();
            check_pixels(&draft.pixels, &expected.pixels, 384, &edit);
            drop(full);
            // The histogram needs the full-frame average after wavelet filtering.
            let overview = preview.render_view(&edit, 384, None).unwrap();
            let expected = reference.render_view(&edit, 384, None).unwrap();
            check_pixels(&overview.pixels, &expected.pixels, 384, &edit);
        }
    }

    #[test]
    #[ignore = "requires AE_RAW_PHOTO pointing to a supported RAW"]
    fn sharpening_survives_drafts_and_matches_full_float_pixels() {
        let source = std::path::PathBuf::from(std::env::var_os("AE_RAW_PHOTO").unwrap());
        let mut preview = Session::open(&source, None, 1600).unwrap();
        let (width, height) = preview.source_size();
        assert!(width > 320 && height > 260);
        let mut full = Session::open(&source, None, 0).unwrap();
        let base = Adjustments { sharpen: 35., lens_profile: 1, ..Default::default() };
        for edit in [
            base,
            Adjustments { sharpen: 56., ..base },
            Adjustments { sharpen_masking: 42., ..base },
            Adjustments { sharpen_detail: 95., sharpen_radius: 0.5, ..base },
            Adjustments { sharpen: 0.1, ..base },
            Adjustments { raw_temperature: 4950., ..base },
            Adjustments { lens_profile: 0, ..base },
        ] {
            let reference = full.render(&edit).unwrap().pixels;
            for rect @ [x,y,w,h] in [[19,37,249,191], [67,55,249,191], [width-251,height-187,251,187]] {
                preview.render_view(&edit, 384, Some(rect)).unwrap();
                let tile = preview.render_view(&edit, 0, Some(rect)).unwrap().pixels;
                let expected = image::imageops::crop_imm(&reference, x, y, w, h).to_image();
                assert!(tile == expected, "sharpening differs at {rect:?}, amount={}", edit.sharpen);
                preview.render_view(&edit, 384, None).unwrap();
            }
        }
    }

    #[test]
    #[ignore = "requires AE_RAW_PHOTO pointing to a supported RAW"]
    fn fit_and_full_size_share_decoded_raw_without_changing_pixels() {
        init().unwrap();
        let source = std::path::PathBuf::from(std::env::var_os("AE_RAW_PHOTO").unwrap());
        let mut session = Session::open(&source, None, 1600).unwrap();
        session.render(&Adjustments::default()).unwrap();
        let detail = Adjustments { sharpen: 35., ..Default::default() };
        for bound in [0, 4096, 2048, 1600] {
            session = session.at_preview_size(bound).unwrap();
            let frame = session.render(&detail).unwrap();
            let mut fresh = Session::open(&source, None, bound).unwrap();
            check_pixels(&frame.pixels, &fresh.render(&detail).unwrap().pixels, bound, &detail);
        }
    }

    #[test]
    #[ignore = "requires AE_RAW_PHOTO pointing to an X-Trans RAF fixture"]
    fn repeated_raw_sessions_produce_identical_pixels() {
        init().unwrap();
        let source = std::path::PathBuf::from(std::env::var_os("AE_RAW_PHOTO").unwrap());
        for bound in [0, 1600, 384] {
            let mut reference = None;
            let mut detailed_reference = None;
            for _ in 0..12 {
                let mut session = Session::open(&source, None, bound).unwrap();
                let frame = session.render(&Adjustments::default()).unwrap();
                if let Some(expected) = reference.as_ref() {
                    assert!(
                        frame.pixels == *expected,
                        "RAF pixels changed at bound {bound}"
                    );
                } else {
                    reference = Some(frame.pixels);
                }
                let detailed = session
                    .render(&Adjustments {
                        sharpen: 40.,
                        noise_luma: 15.,
                        noise_color: 15.,
                        ..Default::default()
                    })
                    .unwrap();
                if let Some(expected) = detailed_reference.as_ref() {
                    assert!(
                        detailed.pixels == *expected,
                        "Detailed RAF pixels changed at bound {bound}"
                    );
                } else {
                    detailed_reference = Some(detailed.pixels);
                }
            }
        }
    }
    #[test]
    #[ignore = "requires AE_RAW_PHOTO with an embedded camera JPEG"]
    fn camera_tone_is_stable_and_preserves_highlight_headroom() {
        let source = std::path::PathBuf::from(std::env::var_os("AE_RAW_PHOTO").unwrap());
        let mut session = Session::open(&source, None, 1600).unwrap();
        let initial = session.render(&Adjustments::default()).unwrap();
        assert!(initial.camera_matched);
        for adjustments in [
            Adjustments {
                exposure: 5.,
                ..Default::default()
            },
            Adjustments {
                raw_temperature: 5500.,
                ..Default::default()
            },
            Adjustments {
                exposure: -2.,
                ..Default::default()
            },
        ] {
            let changed = session.render(&adjustments).unwrap();
            assert!(changed.camera_matched);
            assert_ne!(changed.pixels, initial.pixels);
            if adjustments.exposure == 5. {
                assert!(
                    changed
                        .pixels
                        .pixels()
                        .any(|p| p.0[..3].iter().any(|v| *v > 1.1))
                );
            }
            assert_eq!(
                session.render(&Adjustments::default()).unwrap().pixels,
                initial.pixels
            );
        }
        let mut fresh = Session::open(&source, None, 1600).unwrap();
        assert_eq!(
            fresh.render(&Adjustments::default()).unwrap().pixels,
            initial.pixels
        );
        // Three-pixel strips use scalar LUT interpolation exclusively. Compare
        // a wider, unaligned crop including its tail at multiple exposure gains.
        let (w, h) = session.source_size();
        if w >= 30 && h >= 2 {
            let (x, y, rows) = (w / 2 - 7, h / 4, (h / 2).min(511));
            for exposure in [-2., 0., 1.25, 5.] {
                let edit = Adjustments { exposure, ..Default::default() };
                let wide = session.render_view(&edit, 0, Some([x, y, 15, rows])).unwrap();
                for offset in (0..15).step_by(3) {
                    let strip = session.render_view(&edit, 0, Some([x + offset, y, 3, rows])).unwrap();
                    for (u, v, pixel) in strip.pixels.enumerate_pixels() {
                        assert_eq!(pixel, wide.pixels.get_pixel(offset + u, v));
                    }
                }
            }
        }
    }

    #[test]
    fn native_float_updates_preserve_headroom_and_apply_detail() {
        init().unwrap();
        let image = Rgba32FImage::from_fn(96, 64, |x, y| {
            image::Rgba([
                0.1 + (x % 7) as f32 * 0.02,
                0.2 + (y % 5) as f32 * 0.01,
                0.3,
                1.,
            ])
        });
        let mut session = Session::open(Path::new("native-memory"), Some(&image), 96).unwrap();
        let neutral = session.render(&Adjustments::default()).unwrap();
        for (actual, expected) in neutral.pixels.as_raw().iter().zip(image.as_raw()) {
            assert!((actual - expected).abs() < 0.0001, "{actual} != {expected}");
        }
        let bright = session
            .render(&Adjustments {
                exposure: 1.,
                ..Default::default()
            })
            .unwrap();
        assert!((bright.pixels.get_pixel(0, 0)[0] - 0.2).abs() < 0.0001);
        let detailed = session
            .render(&Adjustments {
                sharpen: 60.,
                noise_luma: 15.,
                noise_color: 15.,
                ..Default::default()
            })
            .unwrap();
        assert_ne!(detailed.pixels, neutral.pixels);
        assert_eq!(
            session.render(&Adjustments::default()).unwrap().pixels,
            neutral.pixels
        );
        let warmer = session
            .render(&Adjustments {
                temperature: 20.,
                ..Default::default()
            })
            .unwrap();
        assert_ne!(warmer.pixels, neutral.pixels);
        assert_eq!(
            session.render(&Adjustments::default()).unwrap().pixels,
            neutral.pixels
        );
        let invalid = Adjustments {
            exposure: f32::NAN,
            ..Default::default()
        };
        assert!(session.render(&invalid).is_err());
        let hdr = Rgba32FImage::from_pixel(32, 32, image::Rgba([4., 2., 1., 0.5]));
        let mut session = Session::open(Path::new("native-hdr"), Some(&hdr), 32).unwrap();
        let recovered = session
            .render(&Adjustments {
                exposure: -2.,
                ..Default::default()
            })
            .unwrap();
        assert!((recovered.pixels.get_pixel(0, 0)[0] - 1.).abs() < 0.001);
        assert!((recovered.pixels.get_pixel(0, 0)[1] - 0.5).abs() < 0.001);
    }
}
