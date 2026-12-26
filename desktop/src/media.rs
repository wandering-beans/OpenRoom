//! Rendering boundary. Search, caching and UI never depend on native frameworks.
use crate::Preview;
use std::path::Path;

impl From<openroom_media::RenderInfo> for Preview {
    fn from(info: openroom_media::RenderInfo) -> Self {
        Self {
            path: String::new(),
            width: info.width,
            height: info.height,
            render_width: info.render_width,
            render_height: info.render_height,
        }
    }
}

pub fn worker_executable() -> std::io::Result<std::path::PathBuf> {
    #[cfg(test)]
    if let Some(path) = std::env::var_os("AE_TEST_EXECUTABLE") {
        return Ok(path.into());
    }
    std::env::current_exe()
}
#[cfg(target_os = "macos")]
mod macos;

#[derive(Clone)]
pub struct Renderer {
    #[cfg(target_os = "macos")]
    native: macos::Renderer,
}
impl Renderer {
    pub fn helper_name() -> Option<&'static std::ffi::OsStr> {
        #[cfg(target_os = "macos")]
        { Some(macos::HELPER_NAME.as_str().as_ref()) }
        #[cfg(not(target_os = "macos"))]
        { None }
    }
    pub fn new(_cache: &Path) -> anyhow::Result<Self> {
        Ok(Self {
            #[cfg(target_os = "macos")]
            native: macos::Renderer::new(_cache)?,
        })
    }
    pub fn cache_key(&self) -> &'static str {
        #[cfg(target_os = "macos")]
        {
            static KEY: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
                format!("{}-media-v5", macos::HELPER_NAME.as_str())
            });
            &KEY
        }
        #[cfg(not(target_os = "macos"))]
        {
            "portable-image-media-v5"
        }
    }
    pub fn library_pixels(
        &self, source: &Path, work_dir: &Path, cancelled: &dyn Fn() -> bool,
    ) -> anyhow::Result<(image::RgbImage, Preview)> {
        anyhow::ensure!(!cancelled(), "プレビュー生成を中止しました。");
        let format = openroom_media::source_format(source)?;
        #[cfg(not(target_os = "macos"))]
        if matches!(format.as_str(), "jpeg" | "jpg" | "png") {
            let (pixels, info) = portable_pixels(source, &format, 1600)?;
            return Ok((pixels.into_rgb8(), info));
        }
        let intermediate = work_dir.join("source.tif");
        let info = self.render_as(&format, source, &intermediate, 1600, cancelled)?;
        Ok((openroom_media::preview::read_srgb(&intermediate)?, info))
    }
    pub fn render(
        &self,
        source: &Path,
        destination: &Path,
        bound: u32,
        cancelled: &dyn Fn() -> bool,
    ) -> anyhow::Result<Preview> {
        anyhow::ensure!(!cancelled(), "表示対象が変更されました。");
        let format = openroom_media::source_format(source)?;
        self.render_as(&format, source, destination, bound, cancelled)
    }
    fn render_as(
        &self, ext: &str, source: &Path, destination: &Path, bound: u32, cancelled: &dyn Fn() -> bool,
    ) -> anyhow::Result<Preview> {
        anyhow::ensure!(
            openroom_catalog::supported(ext),
            "写真ライブラリの対応形式ではありません。"
        );
        #[cfg(target_os = "macos")]
        if ext == "dng" {
            let native = self.native.render(source, destination, bound, cancelled);
            if native.is_ok() || cancelled() || destination.exists() {
                return native;
            }
            // ImageIO can reject the sensor encoding even when the DNG contains
            // a readable camera preview. Try the same isolated reader as other RAWs.
        }
        if openroom_catalog::RAW_EXTENSIONS.contains(&ext)
            || ["heic", "heif", "hif", "tif", "tiff", "avif", "psd", "psb"].contains(&ext)
        {
            #[cfg(test)]
            if std::env::var_os("AE_TEST_EXECUTABLE").is_none() {
                return openroom_media::render(source, destination, bound).map(Into::into);
            }
            let mut command = std::process::Command::new(worker_executable()?);
            command
                .arg("--render-media")
                .arg(source)
                .arg(destination)
                .arg(bound.to_string());
            return run_worker::<openroom_media::RenderInfo>(command, Some(destination), cancelled)
                .map(Into::into);
        }
        #[cfg(target_os = "macos")]
        {
            self.native.render(source, destination, bound, cancelled)
        }
        #[cfg(not(target_os = "macos"))]
        {
            render_portable(source, ext, destination, bound)
        }
    }
}

// Only suppress retries for an empty original or damage confirmed by an independent decoder.
pub(super) fn confirmed_bad_input(source: &Path) -> bool {
    use image::{ImageError, ImageFormat, ImageReader};
    use std::io::{Cursor, Read};
    let Ok(file) = std::fs::File::open(source) else { return false };
    let Ok(metadata) = file.metadata() else { return false };
    if !metadata.is_file() { return false; }
    if metadata.len() == 0 { return true; }
    let limit = 64 * 1024 * 1024;
    if metadata.len() > limit || !matches!(openroom_media::source_format(source).as_deref(),
        Ok("png" | "jpg" | "jpeg" | "tif" | "tiff")) {
        return false;
    }
    let mut bytes = Vec::new();
    if file.take(limit + 1).read_to_end(&mut bytes).is_err() || bytes.len() as u64 != metadata.len() {
        return false;
    }
    let Ok(reader) = ImageReader::new(Cursor::new(bytes)).with_guessed_format() else { return false };
    match reader.format() {
        None => true,
        Some(ImageFormat::Jpeg | ImageFormat::Png | ImageFormat::Tiff) => match reader.decode() {
            Err(ImageError::Decoding(_)) => true,
            Err(ImageError::IoError(error)) => error.kind() == std::io::ErrorKind::UnexpectedEof,
            _ => false,
        },
        _ => false,
    }
}

// Compiled and tested on macOS too, so the portable backend cannot silently rot.
#[cfg(any(not(target_os = "macos"), test))]
fn render_portable(source: &Path, format: &str, destination: &Path, bound: u32) -> anyhow::Result<Preview> {
    let (thumbnail, info) = portable_pixels(source, format, bound)?;
    openroom_media::write_preview(destination, &thumbnail.into_rgba8())?;
    Ok(info)
}

#[cfg(any(not(target_os = "macos"), test))]
fn portable_pixels(source: &Path, format: &str, bound: u32) -> anyhow::Result<(image::DynamicImage, Preview)> {
    #[cfg(target_os = "windows")]
    let resize = openroom_develop::library_thumbnail;
    #[cfg(not(target_os = "windows"))]
    let resize = |_: &image::DynamicImage, _: u32| None;
    let (pixels, info) = openroom_media::preview_pixels(source, format, bound, resize)?;
    Ok((pixels, info.into()))
}

pub(super) fn run_worker<T: serde::de::DeserializeOwned>(
    command: std::process::Command,
    destination: Option<&Path>,
    cancelled: &dyn Fn() -> bool,
) -> anyhow::Result<T> {
    run_worker_with_timeout(command, destination, cancelled, std::time::Duration::from_secs(60))
}

pub(super) fn run_worker_with_timeout<T: serde::de::DeserializeOwned>(
    mut command: std::process::Command, destination: Option<&Path>, cancelled: &dyn Fn() -> bool,
    timeout: std::time::Duration,
) -> anyhow::Result<T> {
    use std::{process::Stdio, time::{Duration, Instant}};
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let output = std::thread::scope(|scope| -> anyhow::Result<std::process::Output> {
        use std::io::Read;
        // Drain both pipes while the child runs; Windows pipe buffers can fill before exit.
        let mut stdout = child.stdout.take().expect("piped stdout");
        let mut stderr = child.stderr.take().expect("piped stderr");
        let stdout = scope.spawn(move || {
            let mut bytes = Vec::new();
            stdout.read_to_end(&mut bytes).map(|_| bytes)
        });
        let stderr = scope.spawn(move || {
            let mut bytes = Vec::new();
            stderr.read_to_end(&mut bytes).map(|_| bytes)
        });
        let start = Instant::now();
        let status = (|| -> anyhow::Result<std::process::ExitStatus> {
            loop {
                if let Some(status) = child.try_wait()? {
                    return Ok(status);
                }
                anyhow::ensure!(
                    !cancelled() && start.elapsed() <= timeout,
                    "表示対象の変更またはタイムアウトにより処理を中止しました。"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
        })();
        if status.is_err() {
            let _ = child.kill();
            let _ = child.wait();
            if let Some(path) = destination {
                let _ = std::fs::remove_file(path);
            }
        }
        let stdout = stdout
            .join()
            .map_err(|_| anyhow::anyhow!("Worker stdout reader panicked"))??;
        let stderr = stderr
            .join()
            .map_err(|_| anyhow::anyhow!("Worker stderr reader panicked"))??;
        Ok(std::process::Output {
            status: status?,
            stdout,
            stderr,
        })
    })?;
    anyhow::ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

pub const METADATA_BATCH: usize = 16;

/// Amortize worker startup without decoding untrusted media in the UI process.
/// A failed worker or an overlong command line falls back to one worker per file.
pub fn metadata_batch(
    paths: &[&Path], cancelled: &dyn Fn() -> bool,
) -> Vec<anyhow::Result<openroom_media::metadata::PhotoMetadata>> {
    type Row = Result<openroom_media::metadata::PhotoMetadata, String>;
    if paths.len() > 1 && (!cfg!(test) || std::env::var_os("AE_TEST_EXECUTABLE").is_some())
        && let Ok(executable) = worker_executable()
    {
        let mut command = std::process::Command::new(executable);
        command.arg("--photo-metadata-batch").args(paths);
        if let Ok(rows) = run_worker::<Vec<Row>>(command, None, cancelled)
            && rows.len() == paths.len()
        {
            return rows.into_iter().map(|r| r.map_err(anyhow::Error::msg)).collect();
        }
    }
    paths.iter().map(|path| read_metadata(path, cancelled)).collect()
}

/// Each caller supplies its own cancellation signal; selection changes do not cancel MCP reads.
pub fn read_metadata(
    source: &Path,
    cancelled: &dyn Fn() -> bool,
) -> anyhow::Result<openroom_media::metadata::PhotoMetadata> {
    anyhow::ensure!(!cancelled(), "Metadata request cancelled");
    #[cfg(not(test))]
    {
        let mut command = std::process::Command::new(std::env::current_exe()?);
        command.arg("--photo-metadata").arg(source);
        run_worker(command, None, cancelled)
    }
    #[cfg(test)]
    {
        openroom_media::metadata::read(source)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renamed_photos_use_their_contents_in_library_develop_and_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let renderer = Renderer::new(dir.path()).unwrap();
        let pixels = image::RgbImage::from_fn(64, 48, |x, y| image::Rgb([x as u8, y as u8, 80]));
        let heic = include_bytes!("../../crates/media-core/tests/fixtures/gradient.heic").as_slice();
        let jpeg = openroom_media::preview::encode(&pixels, false, false).unwrap();
        for (name, bytes) in [("作品.jpeg", heic), ("写真.HEIC", jpeg.as_slice())] {
            let path = dir.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            let work = tempfile::tempdir_in(dir.path()).unwrap();
            let (image, info) = renderer.library_pixels(&path, work.path(), &|| false)
                .unwrap_or_else(|error| panic!("{name}: {error:#}"));
            assert_eq!((info.width, info.height), (64, 48));
            let reference = openroom_media::develop_input::decode(&path).unwrap();
            assert_eq!(image.dimensions(), (64, 48));
            assert_eq!((reference.image.width(), reference.image.height()), (64, 48));
            if bytes == jpeg.as_slice() {
                let expected = reference.image.into_rgb8();
                let actual = image.get_pixel(32, 24);
                let expected = expected.get_pixel(32, 24);
                assert!(actual.0.iter().zip(expected.0).all(|(a, b)| a.abs_diff(b) <= 3));
            }
            assert!(openroom_media::metadata::read(&path).is_ok());
            assert!(!confirmed_bad_input(&path));
            assert_eq!(std::fs::read(path).unwrap(), bytes);
        }
    }
    #[cfg(target_os = "windows")]
    #[test]
    fn worker_drains_large_pipes_and_cancels_on_windows() {
        use std::time::{Duration, Instant};
        let mut command = std::process::Command::new("powershell.exe");
        command.args(["-NoProfile", "-NonInteractive", "-Command",
            "[Console]::Error.Write(('e' * 262144)); [Console]::Out.Write(('\"' + ('x' * 262144) + '\"'))"]);
        let start = Instant::now();
        let response: String =
            run_worker(command, None, &|| start.elapsed() > Duration::from_secs(5)).unwrap();
        assert_eq!(response, "x".repeat(262144));

        let temp = tempfile::tempdir().unwrap();
        let partial = temp.path().join("partial.tmp");
        std::fs::write(&partial, b"partial output").unwrap();
        let mut command = std::process::Command::new("powershell.exe");
        command.args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Start-Sleep -Seconds 30",
        ]);
        let start = Instant::now();
        let result: anyhow::Result<String> = run_worker(command, Some(&partial), &|| {
            start.elapsed() > Duration::from_millis(300)
        });
        assert!(result.is_err());
        assert!(!partial.exists());
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn portable_library_matches_tiff_for_oriented_jpeg_and_transparent_png() {
        use image::{DynamicImage, ExtendedColorType, ImageEncoder};
        let dir = tempfile::tempdir().unwrap();
        let jpeg = dir.path().join("portrait.JPG");
        let png = dir.path().join("alpha.png");
        let rgb = image::RgbImage::from_fn(1603, 801, |x, y| image::Rgb([x as u8, y as u8, (x ^ y) as u8]));
        let mut encoder = image::codecs::jpeg::JpegEncoder::new(std::fs::File::create(&jpeg).unwrap());
        // TIFF-format EXIF with Orientation = 6 (rotate 90 degrees clockwise).
        encoder.set_exif_metadata(b"II\x2a\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0".to_vec()).unwrap();
        encoder.write_image(&rgb, 1603, 801, ExtendedColorType::Rgb8).unwrap();
        let rgba = image::ImageBuffer::from_fn(801, 1603, |x, y| {
            image::Rgba([(x * 77) as u16, (y * 37) as u16, (x ^ y) as u16, (x * y) as u16])
        });
        DynamicImage::ImageRgba16(rgba).save(&png).unwrap();
        for path in [jpeg, png] {
            let reference = dir.path().join("reference.tif");
            let info = openroom_media::render(&path, &reference, 1600).unwrap();
            #[cfg(target_os = "macos")]
            let (pixels, direct) = {
                let (image, info) = portable_pixels(&path, &openroom_media::source_format(&path).unwrap(), 1600).unwrap();
                (image.into_rgb8(), info)
            };
            #[cfg(not(target_os = "macos"))]
            let (pixels, direct) = Renderer::new(dir.path()).unwrap()
                .library_pixels(&path, &dir.path().join("no-temp-directory"), &|| false).unwrap();
            assert_eq!((direct.width, direct.height), (801, 1603));
            assert_eq!((direct.render_width, direct.render_height), (info.render_width, info.render_height));
            assert!(pixels == openroom_media::preview::read_srgb(&reference).unwrap());
            std::fs::remove_file(reference).unwrap();
        }
    }

    #[test]
    fn portable_formats_dimensions_and_errors() {
        let dir = tempfile::tempdir().unwrap();
        for format in [image::ImageFormat::Png, image::ImageFormat::Jpeg] {
            let source = dir.path().join("source");
            image::RgbImage::from_pixel(800, 400, image::Rgb([12, 34, 56]))
                .save_with_format(&source, format)
                .unwrap();
            let before = std::fs::read(&source).unwrap();
            let destination = dir.path().join("output.tmp");
            let format = format.extensions_str()[0];
            let result = render_portable(&source, format, &destination, 384).unwrap();
            assert_eq!((result.width, result.height), (800, 400));
            assert_eq!((result.render_width, result.render_height), (384, 192));
            let (full, info) = portable_pixels(&source, format, 1600).unwrap();
            assert_eq!((full.width(), full.height()), (800, 400));
            assert_eq!((info.render_width, info.render_height), (800, 400));
            assert_eq!(
                image::ImageReader::open(&destination)
                    .unwrap()
                    .with_guessed_format()
                    .unwrap()
                    .decode()
                    .unwrap()
                    .width(),
                384
            );
            assert_eq!(before, std::fs::read(&source).unwrap());
            assert!(render_portable(&source, format, &destination, 0).is_err());
            assert!(render_portable(&source, format, &destination, 384).is_err());
            std::fs::remove_file(&destination).unwrap();
        }
        let bad = dir.path().join("broken.png");
        std::fs::write(&bad, b"broken").unwrap();
        assert!(render_portable(&bad, "png", &dir.path().join("bad.tmp"), 384).is_err());
    }
}
