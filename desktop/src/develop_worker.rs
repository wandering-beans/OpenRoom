//! Persistent, isolated native rendering. Drag frames share an already decoded RAW.
use openroom_develop::{
    self as engine, BaseInfo, RenderInfo, RenderedImage, Settings, WorkingImage,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    borrow::Cow,
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdout, Command, Stdio},
    sync::{Mutex, atomic::{AtomicBool, Ordering}, mpsc},
    time::{Duration, Instant},
};

#[cfg(unix)]
use std::os::{fd::OwnedFd, unix::net::UnixStream as WorkerInput};
#[cfg(target_os = "windows")]
#[path = "develop_pipe.rs"]
mod pipe;
#[cfg(target_os = "windows")]
use pipe::WorkerInput;

#[derive(Serialize, Deserialize)]
struct Request {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    library: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    camera_saturation: Option<f32>,
    #[serde(default)]
    prepare: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    region: Option<[u32; 4]>,
    #[serde(default)]
    shared_draft: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    display_file: Option<PathBuf>,
    source: PathBuf,
    bound: u32,
    settings: Settings,
    base: Option<BaseInfo>,
    bytes: usize,
}
#[derive(Serialize, Deserialize)]
struct Header {
    #[serde(default)]
    base: Option<BaseInfo>,
    info: Option<RenderInfo>,
    error: Option<String>,
    bytes: usize,
}
enum Response {
    Interrupted,
    Prepared(Box<WorkingImage>),
    Rendered(RenderedImage, Box<BaseInfo>),
    Written(RenderInfo, Box<BaseInfo>),
}
type Frame = Result<Response>;

fn sample_bytes(samples: &[f32]) -> Cow<'_, [u8]> {
    #[cfg(target_endian = "little")]
    { Cow::Borrowed(image::EncodableLayout::as_bytes(samples)) }
    #[cfg(target_endian = "big")]
    { Cow::Owned(samples.iter().flat_map(|sample| sample.to_le_bytes()).collect()) }
}

struct Worker {
    child: Child,
    input: WorkerInput,
    output: mpsc::Receiver<Frame>,
    reader: Option<std::thread::JoinHandle<()>>,
    loaded: Option<(PathBuf, u32, u64, std::time::SystemTime)>,
    draft_only: bool,
    source_id: Option<String>,
}
const KEEP_WARM: Duration = Duration::from_secs(180);

fn can_handoff(source: &Path) -> bool {
    openroom_media::is_raw(source)
        && !source.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("srf"))
}

#[derive(Default)]
struct Workers {
    current: Option<Worker>,
    previous: Option<Worker>,
    idle_since: Option<Instant>,
}
impl Workers {
    // One sleeper per occupied slot. Requests hold the same lock through the whole render.
    fn used(&mut self, slot: &'static Mutex<Self>) {
        if self.current.is_none() && self.previous.is_none() { return; }
        if self.idle_since.replace(Instant::now()).is_some() { return; }
        let sleeper = std::thread::Builder::new().spawn(move || {
            let mut wait = KEEP_WARM;
            loop {
                std::thread::sleep(wait);
                let mut workers = slot.lock().unwrap();
                wait = KEEP_WARM.saturating_sub(workers.idle_since.unwrap().elapsed());
                if wait.is_zero() {
                    let expired = std::mem::take(&mut *workers);
                    drop(workers);
                    drop(expired);
                    return;
                }
            }
        });
        if sleeper.is_err() { *self = Self::default(); }
    }
    fn select_draft(&mut self, source: &Path) {
        if !openroom_media::is_raw(source) || !crate::preview_queue::raw_cache_headroom() {
            self.previous = None;
            return;
        }
        let loaded = |worker: &Worker| worker.loaded.as_ref().is_some_and(|key| key.0 == source);
        if self.current.as_ref().is_some_and(loaded) { return; }
        let retain = self.current.as_ref().is_some_and(|worker| worker.source_id.is_some()
            && worker.loaded.as_ref().is_some_and(|key| openroom_media::is_raw(&key.0)));
        if retain {
            // Keep only identifiable RAWs; reuse the evicted process for the incoming photo.
            std::mem::swap(&mut self.current, &mut self.previous);
        } else if self.previous.as_ref().is_some_and(loaded) {
            self.current = self.previous.take();
        }
    }

    // Only called with FULL locked. Never wait for a draft or displace a live
    // decoder for the same photo. The worker owns the RAW, so no pixels move.
    fn take_selected(&mut self, source: &Path) {
        if self.current.as_ref().and_then(|w| w.loaded.as_ref()).is_some_and(|key| key.0 == source)
            || !can_handoff(source)
        {
            return;
        }
        let Ok(mut draft) = INTERACTIVE.try_lock() else { return };
        if draft.current.as_ref().is_some_and(|w| w.source_id.is_some()) && source_ready(&draft, source) {
            let selected = draft.current.take();
            drop(draft);
            self.current = selected;
        }
    }
}
static INTERACTIVE: Mutex<Workers> = Mutex::new(Workers {current: None, previous: None, idle_since: None});
static FULL: Mutex<Workers> = Mutex::new(Workers {current: None, previous: None, idle_since: None});

// On Windows, the updater exits the parent immediately. Drain the two reusable
// child-process pools first and keep them closed while NSIS takes over the files.
#[cfg(any(windows, test))]
pub(crate) fn with_workers_stopped<T>(install: impl FnOnce() -> crate::Reply<T>) -> crate::Reply<T> {
    let busy = "プレビューの生成が終わってから更新してください。";
    let mut full = FULL.try_lock().map_err(|_| busy)?;
    let mut draft = INTERACTIVE.try_lock().map_err(|_| busy)?;
    for slot in [&mut *full, &mut *draft] {
        // Leave the idle timer intact in case setup fails and this app stays open.
        slot.current = None;
        slot.previous = None;
    }
    install()
}
// A new viewport can arrive while the previous whole-photo histogram owns FULL.
static WAITING_FOR_DISPLAY: AtomicBool = AtomicBool::new(false);
const OVERVIEW_INTERRUPTED: &str = "Overview interrupted";

fn read_frame(reader: &mut impl BufRead) -> Frame {
    let mut header = String::new();
    (&mut *reader).take(8 * 1024 * 1024 + 1).read_line(&mut header)?;
    ensure!(header.len() <= 8 * 1024 * 1024, "Invalid develop frame header");
    if !header.ends_with('\n') {
        return Err(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "develop worker disconnected during frame header",
        ).into());
    }
    let header: Header = serde_json::from_str(&header)?;
    if let Some(error) = header.error {
        if error == OVERVIEW_INTERRUPTED && header.bytes == 0 {
            return Ok(Response::Interrupted);
        }
        anyhow::bail!("{error}");
    }
    let base = header.base.context("Missing develop source metadata")?;
    let Some(info) = header.info else {
        return read_base(reader, base, header.bytes)
            .map(|base| Response::Prepared(Box::new(base)));
    };
    let pixels = u64::from(info.width) * u64::from(info.height);
    ensure!(pixels > 0 && pixels <= openroom_media::MAX_DEVELOP_PIXELS, "Invalid develop frame dimensions");
    if header.bytes == 0 {
        return Ok(Response::Written(info, Box::new(base)));
    }
    ensure!(
        header.bytes as u64 == pixels * 4,
        "Invalid develop frame dimensions"
    );
    let mut bytes = vec![0; header.bytes];
    reader.read_exact(&mut bytes)?;
    let image = image::RgbaImage::from_raw(info.width, info.height, bytes)
        .context("Invalid develop frame")?;
    Ok(Response::Rendered(
        RenderedImage { image, info },
        Box::new(base),
    ))
}
fn read_base(reader: &mut impl Read, info: BaseInfo, bytes: usize) -> Result<WorkingImage> {
    let count = u64::from(info.width) * u64::from(info.height);
    ensure!(
        count > 0 && count <= openroom_media::MAX_DEVELOP_PIXELS && bytes as u64 == count * 16,
        "Invalid resident input dimensions"
    );
    let mut samples = vec![0.; count as usize * 4];
    let mut buffer = [0u8; 16 * 1024];
    for chunk in samples.chunks_mut(buffer.len() / 4) {
        reader.read_exact(&mut buffer[..chunk.len() * 4])?;
        for (sample, bytes) in chunk.iter_mut().zip(buffer.as_chunks::<4>().0) {
            *sample = f32::from_le_bytes(*bytes);
        }
    }
    ensure!(
        samples
            .as_chunks::<4>()
            .0
            .iter()
            .all(|p| p.iter().all(|v| v.is_finite()) && (0. ..=1.).contains(&p[3])),
        "Invalid resident samples"
    );
    let pixels = image::Rgba32FImage::from_raw(info.width, info.height, samples)
        .context("Invalid resident image")?;
    Ok(WorkingImage { pixels, info })
}

fn frame_pipe() -> (Option<ChildStdout>, Stdio) {
    // Darwin's small pipe buffers cause frequent context switches for multi-MB
    // frames. Keep the regular pipe if the OS refuses either buffer size.
    #[cfg(target_os = "macos")]
    if let Ok((reader, writer)) = WorkerInput::pair()
        && socket2::SockRef::from(&reader).set_recv_buffer_size(512 * 1024).is_ok()
        && socket2::SockRef::from(&writer).set_send_buffer_size(512 * 1024).is_ok()
    {
        return (Some(OwnedFd::from(reader).into()), OwnedFd::from(writer).into());
    }
    (None, Stdio::piped())
}

impl Worker {
    fn start(import: bool) -> Result<Self> {
        let _start = engine::timing::start("worker-start");
        #[cfg(unix)]
        let (input, child_input) = {
            let (input, child_input) = WorkerInput::pair()?;
            input.set_write_timeout(Some(Duration::from_millis(10)))?;
            (input, Stdio::from(OwnedFd::from(child_input)))
        };
        #[cfg(target_os = "windows")]
        let child_input = Stdio::piped();
        let (reader, child_output) = frame_pipe();
        let mut child = Command::new(crate::media::worker_executable()?)
            .arg(if import {
                "--develop-import"
            } else {
                "--develop-resident"
            })
            // Imports can run concurrently. A single foreground sensor can use more cores.
            .env("OPENROOM_OVERVIEW_INTERRUPT", "1")
            .envs((!import).then_some(("OPENROOM_CACHE_WB", "1")))
            .stdin(child_input)
            .stdout(child_output)
            .stderr(Stdio::inherit())
            .spawn()?;
        #[cfg(target_os = "windows")]
        let input = WorkerInput::new(
            child
                .stdin
                .take()
                .context("Missing develop worker stdin")?,
        );
        let mut stdout = BufReader::new(
            reader.or_else(|| child.stdout.take())
                .context("Missing develop worker stdout")?,
        );
        let (send, output) = mpsc::sync_channel(1);
        let reader = std::thread::spawn(move || {
            loop {
                let frame = read_frame(&mut stdout);
                let failed = frame.is_err();
                if send.send(frame).is_err() || failed {
                    break;
                }
            }
        });
        Ok(Self {
            child,
            input,
            output,
            reader: Some(reader),
            loaded: None,
            draft_only: false,
            source_id: None,
        })
    }
    fn request(
        &mut self,
        request: &mut Request,
        working: Option<&WorkingImage>,
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> Frame {
        let metadata = std::fs::metadata(&request.source)?;
        let key = (
            request.source.clone(),
            request.bound,
            metadata.len(),
            metadata.modified()?,
        );
        let pixels = if let Some(working) = working.filter(|working| {
            self.loaded.as_ref() != Some(&key) && working.info.source_kind != "raw-fast-linear"
        }) {
            request.base = Some(working.info.clone());
            sample_bytes(working.pixels.as_raw())
        } else {
            Cow::Borrowed(&[][..])
        };
        request.bytes = pixels.len();
        let started = std::time::Instant::now();
        let overview = request.shared_draft && request.bound == 384 && request.region.is_none()
            && (request.settings.noise_luma > 0. || request.settings.noise_color > 0.)
            && request.settings.sharpen == 0. && !request.settings.defringe;
        if overview { WAITING_FOR_DISPLAY.store(false, Ordering::Relaxed); }
        let mut header = serde_json::to_vec(request)?;
        header.push(b'\n');
        #[cfg(target_os = "windows")]
        {
            ensure!(!cancelled(), "現像対象が変更されました。");
            self.input.send(header, pixels.into_owned())?;
        }
        #[cfg(unix)]
        for mut bytes in [header.as_slice(), pixels.as_ref()] {
            while !bytes.is_empty() {
                ensure!(!cancelled(), "現像対象が変更されました。");
                ensure!(
                    started.elapsed() < Duration::from_secs(120),
                    "develop worker timed out"
                );
                match self.input.write(bytes) {
                    Ok(0) => anyhow::bail!("develop worker disconnected"),
                    Ok(written) => bytes = &bytes[written..],
                    Err(error)
                        if [
                            std::io::ErrorKind::WouldBlock,
                            std::io::ErrorKind::TimedOut,
                            std::io::ErrorKind::Interrupted,
                        ]
                        .contains(&error.kind()) => {}
                    Err(error) => return Err(error.into()),
                }
            }
        }
        loop {
            ensure!(!cancelled(), "現像対象が変更されました。");
            ensure!(
                started.elapsed() < Duration::from_secs(120),
                "develop worker timed out"
            );
            #[cfg(target_os = "windows")]
            self.input.check()?;
            match self.output.recv_timeout(Duration::from_millis(10)) {
                Ok(result) => {
                    if result.is_ok() {
                        self.loaded = Some(key);
                        self.draft_only = request.bound == 384 && !request.shared_draft;
                        // The overview always renders from the 384px sensor cache. Drain its
                        // bounded response before discarding a stale histogram, so the next
                        // viewport reuses the decoder without racing a cancellation byte.
                        if overview && WAITING_FOR_DISPLAY.load(Ordering::Relaxed) {
                            return Ok(Response::Interrupted);
                        }
                    }
                    return result;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(error) => return Err(error.into()),
            }
        }
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        // Release a reader blocked on a full response channel before joining it.
        let (_, empty) = mpsc::channel();
        drop(std::mem::replace(&mut self.output, empty));
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

pub fn render(
    working: &WorkingImage,
    settings: &Settings,
    bound: u32,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<RenderedImage> {
    if cfg!(test) && std::env::var_os("AE_TEST_EXECUTABLE").is_none() {
        return engine::render(working, settings, cancelled);
    }
    let Some(source) = working.info.native_source.clone() else {
        return engine::render(working, settings, cancelled);
    };
    settings.validate()?;
    match request(
        &mut Request {
            library: Some(false),
            camera_saturation: working.info.camera_saturation,
            region: None,
            display_file: None,
            shared_draft: false,
            prepare: false,
            source,
            bound,
            settings: settings.clone(),
            base: None,
            bytes: 0,
        },
        Some(working),
        cancelled,
        cancelled,
    )? {
        Response::Rendered(frame, _) => Ok(frame),
        _ => anyhow::bail!("Expected rendered frame"),
    }
}

pub fn prepare(
    source: &Path,
    bound: u32,
    camera_saturation: Option<f32>,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<WorkingImage> {
    if cfg!(test) && std::env::var_os("AE_TEST_EXECUTABLE").is_none() {
        return engine::prepare_with_camera_saturation(source, bound, camera_saturation);
    }
    let source = source.canonicalize()?;
    match request(
        &mut Request {
            library: Some(false),
            camera_saturation,
            region: None,
            display_file: None,
            shared_draft: false,
            prepare: true,
            source: source.clone(),
            bound,
            settings: Settings::default(),
            base: None,
            bytes: 0,
        },
        None,
        cancelled,
        cancelled,
    )? {
        Response::Prepared(base) => {
            ensure!(
                base.info.native_source.as_ref() == Some(&source),
                "Unexpected prepared source"
            );
            Ok(*base)
        }
        _ => anyhow::bail!("Expected prepared frame"),
    }
}

fn request(
    request: &mut Request,
    working: Option<&WorkingImage>,
    cancelled: &(dyn Fn() -> bool + Sync),
    interrupt: &(dyn Fn() -> bool + Sync),
) -> Frame {
    let slot = if request.bound == 384 {
        &INTERACTIVE
    } else {
        &FULL
    };
    let mut worker = lock_workers(slot, cancelled)?;
    if request.bound == 384 {
        worker.select_draft(&request.source);
    } else if !request.prepare && working.is_none() {
        worker.take_selected(&request.source);
    }
    let result = exchange(&mut worker.current, false, request, working, interrupt);
    worker.used(slot);
    ensure!(!cancelled(), "現像対象が変更されました。");
    result
}

fn lock_workers<'a>(slot: &'a Mutex<Workers>, cancelled: &(dyn Fn() -> bool + Sync))
    -> Result<std::sync::MutexGuard<'a, Workers>> {
    loop {
        ensure!(!cancelled(), "現像対象が変更されました。");
        match slot.try_lock() {
            Ok(worker) => return Ok(worker),
            Err(std::sync::TryLockError::WouldBlock) => {
                if std::ptr::eq(slot, &FULL) { WAITING_FOR_DISPLAY.store(true, Ordering::Relaxed); }
                std::thread::sleep(Duration::from_millis(5))
            }
            Err(error) => anyhow::bail!("develop worker lock failed: {error}"),
        }
    }
}

fn exchange(
    worker: &mut Option<Worker>,
    import: bool,
    request: &mut Request,
    working: Option<&WorkingImage>,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Frame {
    let source_id = crate::library_previews::file_id(&request.source);
    // A same-path replacement can preserve size and mtime in the native session's key.
    if let Some(current) = worker
        && current.loaded.as_ref().is_some_and(|(p, _, _, _)| p == &request.source)
        && current.source_id != source_id
    {
        *worker = None;
    }
    if worker.is_none() {
        *worker = Some(Worker::start(import)?);
    }
    let current = worker.as_mut().unwrap();
    current.source_id = source_id;
    let frame = current.request(request, working, cancelled).and_then(|frame| {
        ensure!(
            current.source_id == crate::library_previews::file_id(&request.source),
            "生成中に原本が変更されました。"
        );
        Ok(frame)
    });
    if frame.is_err() {
        *worker = None;
    }
    frame
}

// Never queue speculative work behind an active slider request.
pub(super) fn warm_interactive(
    source: &Path,
    settings: &Settings,
    working: Option<&WorkingImage>,
    camera_saturation: impl FnOnce() -> Option<f32>,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<()> {
    if cancelled() || (cfg!(test) && std::env::var_os("AE_TEST_EXECUTABLE").is_none()) {
        return Ok(());
    }
    let source = source.canonicalize()?;
    if working.is_none() {
        // The selected RAW already has an active or ready display decoder.
        if FULL.try_lock().map_or(true, |slot| source_ready(&slot, &source)) { return Ok(()); }
    }
    let Ok(mut worker) = INTERACTIVE.try_lock() else {
        return Ok(());
    };
    worker.select_draft(&source);
    // A selected library preview may already have the high-quality projection.
    if source_ready(&worker, &source) {
        return Ok(());
    }
    let mut warmup = raw_request(source, 384, camera_saturation(), settings);
    exchange(&mut worker.current, false, &mut warmup, working, cancelled)?;
    worker.used(&INTERACTIVE);
    Ok(())
}

fn raw_request(source: PathBuf, bound: u32, camera_saturation: Option<f32>, settings: &Settings) -> Request {
    Request {
        library: Some(false),
        region: None,
        display_file: None,
        shared_draft: false,
        camera_saturation,
        prepare: false,
        source,
        bound,
        settings: settings.clone(),
        base: None,
        bytes: 0,
    }
}

// Cold display requests publish a disk cache entry. Later adjustments can return inline.
pub(super) fn display_loaded(source: &Path) -> bool {
    let Ok(source) = source.canonicalize() else { return false };
    FULL.try_lock().ok().is_some_and(|slot| full_source_ready(&slot, &source))
}

// A released slider can catch its last draft holding this worker. Wait for that response
// before deciding whether the settled 1600px edit needs a disk-cache render.
pub(super) fn display_ready(source: &Path, cancelled: &(dyn Fn() -> bool + Sync)) -> Result<bool> {
    let source = source.canonicalize()?;
    let workers = lock_workers(&FULL, cancelled)?;
    Ok(full_source_ready(&workers, &source))
}

fn full_source_ready(slot: &Workers, source: &Path) -> bool {
    slot.current.as_ref().is_some_and(|worker| !worker.draft_only) && source_ready(slot, source)
}

fn source_ready(slot: &Workers, source: &Path) -> bool {
    let Some(worker) = &slot.current else { return false };
    let Some((path, _, len, time)) = &worker.loaded else { return false };
    if path != source { return false; }
    let Ok(metadata) = source.metadata() else { return false };
    let Ok(modified) = metadata.modified() else { return false };
    *len == metadata.len() && *time == modified
        && worker.source_id == crate::library_previews::file_id(source)
}

#[cfg(test)]
pub(super) fn raw_preview(
    source: &Path,
    bound: u32,
    camera_saturation: Option<f32>,
    settings: &Settings,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<(RenderedImage, BaseInfo)> {
    raw_view(source, bound, camera_saturation, settings, None, false, PreviewSignals { cancelled, interrupt: cancelled })
}

// A superseded edit can finish in a warm worker. Switching photos must stop it.
pub(super) struct PreviewSignals<'a> {
    pub cancelled: &'a (dyn Fn() -> bool + Sync),
    pub interrupt: &'a (dyn Fn() -> bool + Sync),
}

pub(super) fn raw_view(source: &Path, bound: u32, camera_saturation: Option<f32>, settings: &Settings,
    region: Option<[u32; 4]>, interactive: bool, signals: PreviewSignals<'_>,
) -> Result<(RenderedImage, BaseInfo)> {
    let PreviewSignals { cancelled, interrupt } = signals;
    let mut input = raw_request(source.canonicalize()?, bound, camera_saturation, settings);
    input.region = region;
    if interactive && bound == 384 {
        // An interrupted display edit can still be draining. Don't decode the same
        // sensor from scratch when the only warm worker is briefly busy.
        let mut display = match FULL.try_lock() {
            Ok(worker) => Some(worker),
            Err(_) if INTERACTIVE.try_lock().is_ok_and(|s| source_ready(&s, &input.source)) => None,
            Err(_) => Some(lock_workers(&FULL, cancelled)?),
        };
        ensure!(!cancelled(), "現像対象が変更されました。");
        if let Some(workers) = display.as_mut() {
            workers.take_selected(&input.source);
        }
        // After idle eviction, start with a fast demosaic in the display process.
        // Release can then reuse the sensor even if it arrives during the first drag.
        if let Some(mut workers) = display.filter(|s| source_ready(s, &input.source)
            || (s.current.is_none() && INTERACTIVE.try_lock().is_ok_and(|draft|
                draft.current.is_none() && draft.previous.is_none()))) {
            input.shared_draft = workers.current.as_ref().is_some_and(|worker| !worker.draft_only);
            let frame = exchange(&mut workers.current, false, &mut input, None, interrupt)?;
            workers.used(&FULL);
            ensure!(!cancelled(), "現像対象が変更されました。");
            return raw_result(frame, &input.source);
        }
    }
    // Drain an in-flight display edit so the next gesture can reuse the decoded RAW.
    raw_result(request(&mut input, None, cancelled, interrupt)?, &input.source)
}

// Write a large settled frame straight into the foreground job's private directory.
// Only metadata crosses the worker pipe; the parent validates and publishes the file.
pub(super) fn write_raw_display(
    source: &Path, bound: u32, gain: Option<f32>, settings: &Settings, output: PathBuf,
    cancelled: &(dyn Fn() -> bool + Sync), interrupt: &(dyn Fn() -> bool + Sync),
) -> Result<(RenderInfo, BaseInfo)> {
    let mut input = raw_request(source.canonicalize()?, bound, gain, settings);
    input.display_file = Some(output);
    let Response::Written(info, base) = request(&mut input, None, cancelled, interrupt)? else {
        anyhow::bail!("Expected a staged RAW display image");
    };
    ensure!(base.native_source.as_ref() == Some(&input.source), "Unexpected RAW source");
    Ok((info, *base))
}

fn raw_result(response: Response, source: &Path) -> Result<(RenderedImage, BaseInfo)> {
    match response {
        Response::Interrupted => anyhow::bail!("Preview cancelled"),
        Response::Rendered(frame, base) => {
            ensure!(base.native_source.as_deref() == Some(source), "Unexpected RAW source");
            Ok((frame, *base))
        }
        _ => anyhow::bail!("Expected rendered RAW frame"),
    }
}

// Only the selected photo may occupy the editor's display worker during prefetch.
pub(super) fn try_prefetch_selected(
    source: &Path, gain: Option<f32>, settings: &Settings, cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<Option<(RenderedImage, BaseInfo)>> {
    let Ok(mut workers) = FULL.try_lock() else { return Ok(None) };
    let mut input = raw_request(source.canonicalize()?, 1600, gain, settings);
    workers.take_selected(&input.source);
    let response = exchange(&mut workers.current, false, &mut input, None, cancelled)?;
    workers.used(&FULL);
    raw_result(response, &input.source).map(Some)
}

// Each batch thread owns its decoder and drops it when the batch ends.
thread_local! {
    static IMPORT: std::cell::RefCell<Option<Worker>> = const { std::cell::RefCell::new(None) };
    static IMPORT_THREAD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub fn begin_batch() {
    IMPORT_THREAD.set(
        (!cfg!(test) || std::env::var_os("AE_TEST_EXECUTABLE").is_some())
            && std::env::var_os("AE_BENCH_SEPARATE_WORKERS").is_none(),
    );
}

pub fn library(
    source: &Path,
    settings: &Settings,
    gain: Option<f32>,
    cancelled: &(dyn Fn() -> bool + Sync),
    selected: &dyn Fn() -> bool,
) -> Option<Result<crate::develop::LibraryPixels>> {
    let batch = IMPORT_THREAD.get();
    if !batch && (!openroom_media::is_raw(source)
        || (cfg!(test) && std::env::var_os("AE_TEST_EXECUTABLE").is_none())
        || std::env::var_os("AE_BENCH_SEPARATE_WORKERS").is_some()) {
        return None;
    }
    let render = |slot: &mut Option<Worker>| {
        let _worker = engine::timing::start("import-pipe-round-trip");
        ensure!(!cancelled(), "Library preview cancelled");
        let mut request = raw_request(source.to_owned(), 1600, gain, settings);
        request.library = Some(true);
        let reply = exchange(slot, true, &mut request, None, cancelled).or_else(|error| {
            // Decoder errors arrive as a complete error frame. Retry only a broken transport.
            use std::io::ErrorKind::{BrokenPipe, ConnectionReset, UnexpectedEof};
            let disconnected = error.downcast_ref::<std::io::Error>()
                .is_some_and(|io| matches!(io.kind(), UnexpectedEof | BrokenPipe | ConnectionReset));
            if disconnected && !cancelled() {
                exchange(slot, true, &mut request, None, cancelled)
            } else {
                Err(error)
            }
        });
        let (frame, base) = match reply {
            Ok(Response::Rendered(frame, base)) => (frame, base),
            other => {
                *slot = None;
                return Err(other
                    .err()
                    .unwrap_or_else(|| anyhow::anyhow!("Missing library pixels")));
            }
        };
        ensure!(
            base.source_width > 0 && base.source_height > 0 && frame.info.width.max(frame.info.height) <= 1600,
            "Invalid library preview dimensions"
        );
        let preview = crate::Preview {
            path: String::new(),
            width: base.source_width as usize,
            height: base.source_height as usize,
            render_width: frame.info.width as usize,
            render_height: frame.info.height as usize,
        };
        // Pass the decoded RAW to the selected photo's editor while the library encodes its pixels.
        if selected() && can_handoff(source) && slot.as_ref().is_some_and(|w| w.source_id.is_some())
            && !FULL.try_lock().is_ok_and(|display| full_source_ready(&display, source))
            && let Ok(mut editor) = INTERACTIVE.try_lock()
        {
            editor.select_draft(source);
            let ready = editor.current.as_ref().is_some_and(|w|
                w.loaded.as_ref().is_some_and(|k| k.0 == source && k.1 == 384)
                && w.source_id == crate::library_previews::file_id(source));
            if !ready {
                editor.current = slot.take();
                editor.used(&INTERACTIVE);
            }
        }
        Ok((
            openroom_media::into_preview_rgb(frame.image)?,
            preview,
            base.camera_profile(),
        ))
    };
    // A visible RAW outside a batch still uses the pixel pipe. Drop its decoder when
    // this job ends so a general-purpose thread never retains a photo-sized session.
    Some(if batch { IMPORT.with_borrow_mut(render) } else { render(&mut None) })
}

fn render_pool(import: bool) -> Result<rayon::ThreadPool> {
    let threads = if import {
        4
    } else {
        std::thread::available_parallelism()
            .map_or(4, usize::from)
            .min(8)
    };
    Ok(rayon::ThreadPoolBuilder::new().num_threads(threads).build()?)
}

pub fn run(import: bool) -> Result<()> {
    let mut background = import;
    let mut pool = render_pool(background)?;
    let mut input = BufReader::new(std::io::stdin().lock());
    let mut output = std::io::BufWriter::new(std::io::stdout());
    let mut resident: Option<(_, engine::PreviewRenderer)> = None;
    let mut raw_stage: Option<engine::RawPreviewStage> = None;
    let mut fit_stage: Option<engine::RawPreviewStage> = None;
    let mut draft_stage = None;
    let mut last_source = None;
    loop {
        let mut line = String::new();
        if (&mut input)
            .take(8 * 1024 * 1024 + 1)
            .read_line(&mut line)?
            == 0
        {
            return Ok(());
        }
        ensure!(
            line.len() <= 8 * 1024 * 1024 && line.ends_with('\n'),
            "Invalid resident request"
        );
        // Cancellation is a one-way wakeup, never a second frame request.
        if line == "\n" { continue; }
        let request: Request = serde_json::from_str(&line)?;
        request.settings.validate()?;
        let transferred = if let Some(info) = request.base.clone() {
            ensure!(
                info.native_source.as_ref() == Some(&request.source),
                "Invalid resident source"
            );
            // An explicitly transferred base supersedes the previous image and its cached stages.
            resident = None;
            raw_stage = None;
            fit_stage = None;
            draft_stage = None;
            Some(read_base(&mut input, info, request.bytes)?)
        } else {
            ensure!(request.bytes == 0, "Unexpected resident input bytes");
            None
        };
        let import = request.library.unwrap_or(import);
        if background && !import {
            pool = render_pool(false)?;
            background = false;
        }
        // Older clients can queue a cancellation byte with the request.
        let interrupted = request.shared_draft && request.bound == 384 && request.region.is_none()
            && input.buffer().starts_with(b"\n");
        let result = pool.install(|| -> Result<Option<(RenderedImage, BaseInfo)>> {
            ensure!(!interrupted, "{OVERVIEW_INTERRUPTED}");
            ensure!(
                request.bound == 0 || request.bound <= 4096,
                "Invalid resident preview bound"
            );
            if last_source.as_ref() != Some(&request.source) {
                // Raster inputs and pre-calibrated RAWs can leave different native caches active.
                resident = None;
                raw_stage = None;
                fit_stage = None;
                draft_stage = None;
                engine::release_raw_source()?;
                last_source = Some(request.source.clone());
            }
            if import && !request.prepare && transferred.is_none() && request.bound == 1600 && openroom_media::is_raw(&request.source) {
                return engine::render_raw_display(&request.source, &request.settings, request.camera_saturation).map(Some);
            }
            if !import && !request.prepare && transferred.is_none() && matches!(request.bound, 0 | 384 | 1600..=4096)
                && openroom_media::is_raw(&request.source) {
                resident = None;
                let stage = if request.bound == 384 {
                    &mut draft_stage
                } else if request.bound == 0 {
                    if request.region.is_none() || fit_stage.as_mut().is_some_and(|s| !s.retain_for_zoom_switch()) {
                        fit_stage = None;
                    }
                    &mut raw_stage
                } else {
                    if raw_stage.as_mut().is_some_and(|s| !s.retain_for_zoom_switch()) { raw_stage = None; }
                    &mut fit_stage
                };
                return engine::RawPreviewStage::render_view(stage, &request.source, request.bound,
                    &request.settings, request.camera_saturation, request.region, request.shared_draft).map(Some);
            }
            raw_stage = None;
            fit_stage = None;
            draft_stage = None;
            let metadata = std::fs::metadata(&request.source)?;
            let key = (
                request.source.clone(),
                request.bound,
                metadata.len(),
                metadata.modified()?,
                request.camera_saturation,
            );
            if resident
                .as_ref()
                .is_none_or(|(previous, renderer)| previous != &key
                    || !engine::raw_profile_is_current(&renderer.working().info))
            {
                // Free the previous resolution before allocating another full float image.
                resident.take();
                let _prepare = engine::timing::start("prepare");
                let base = match transferred {
                    Some(base) => base,
                    None => engine::prepare_with_camera_saturation(
                        &request.source, request.bound, request.camera_saturation,
                    )?,
                };
                resident = Some((key, engine::PreviewRenderer::new(base)));
            }
            if request.prepare {
                return Ok(None);
            }
            let _render = engine::timing::start("develop");
            let renderer = &mut resident.as_mut().unwrap().1;
            let frame = if let Some(rect) = request.region {
                ensure!(!import && request.bound == 0 && !openroom_media::is_raw(&request.source), "Invalid viewport");
                engine::render_raster_region(renderer.working(), &request.settings, rect)?
            } else if import {
                engine::render(renderer.working(), &request.settings, &|| false)?
            } else {
                renderer.render(&request.settings, &|| false)?
            };
            Ok(Some((frame, renderer.working().info.clone())))
        });
        let result = result.and_then(|rendered| {
            rendered.map(|(frame, base)| -> Result<_> {
                let bytes = if let Some(path) = &request.display_file {
                    ensure!(!import && !request.prepare && request.region.is_none() && matches!(request.bound, 0 | 1601..=4096)
                        && base.raw.is_some(), "Invalid RAW display file request");
                    openroom_media::write_display_preview(path, frame.image)?;
                    Vec::new()
                } else {
                    frame.image.into_raw()
                };
                Ok((frame.info, base, bytes))
            }).transpose()
        });
        let (header, bytes) = match result {
            Ok(None) => {
                let base = resident.as_ref().unwrap().1.working();
                serde_json::to_writer(
                    &mut output,
                    &Header {
                        base: Some(base.info.clone()),
                        info: None,
                        error: None,
                        bytes: base.pixels.as_raw().len() * 4,
                    },
                )?;
                output.write_all(b"\n")?;
                output.write_all(&sample_bytes(base.pixels.as_raw()))?;
                output.flush()?;
                continue;
            }
            Ok(Some((info, base, bytes))) => (
                Header {
                    base: Some(base),
                    bytes: bytes.len(),
                    info: Some(info),
                    error: None,
                },
                bytes,
            ),
            Err(error) => (
                Header {
                    base: None,
                    bytes: 0,
                    info: None,
                    error: Some(format!("{error:#}")),
                },
                Vec::new(),
            ),
        };
        let _write = engine::timing::start("pipe-write");
        serde_json::to_writer(&mut output, &header)?;
        output.write_all(b"\n")?;
        output.write_all(&bytes)?;
        output.flush()?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_waits_for_active_workers_and_unlocks_both_pools_on_failure() {
        let active = INTERACTIVE.lock().unwrap();
        assert!(with_workers_stopped::<()>(|| panic!("installer must not run")).is_err());
        drop(active);
        let result: crate::Reply<()> = with_workers_stopped(|| {
            assert!(INTERACTIVE.try_lock().is_err() && FULL.try_lock().is_err());
            Err("setup failed".into())
        });
        assert_eq!(result.unwrap_err(), "setup failed");
        with_workers_stopped(|| Ok(())).unwrap();
    }

    // Simulate idle eviction without touching the reaper timers.
    fn clear_workers() {
        for slot in [&FULL, &INTERACTIVE] {
            let mut workers = slot.lock().unwrap();
            workers.current = None;
            workers.previous = None;
        }
    }

    #[test]
    #[ignore = "requires AE_TEST_EXECUTABLE pointing to the shipped develop worker"]
    fn resident_worker_recovers_after_exit_and_cancellation() {
        assert!(std::env::var_os("AE_TEST_EXECUTABLE").is_some());
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("photo.png");
        image::RgbaImage::from_fn(96, 64, |x, y| {
            image::Rgba([x as u8 * 2, y as u8 * 3, 80, 200])
        })
        .save(&source)
        .unwrap();
        let base = prepare(&source, 384, None, &|| false).unwrap();
        assert_eq!(base.pixels, engine::prepare(&source, 384).unwrap().pixels);
        let settings = Settings {
            exposure: 0.5,
            ..Default::default()
        };
        let first = render(&base, &settings, 384, &|| false).unwrap();
        assert_eq!(
            first.image,
            engine::render(&base, &settings, &|| false).unwrap().image
        );
        {
            let mut worker = INTERACTIVE.lock().unwrap();
            let child = &mut worker.current.as_mut().unwrap().child;
            child.kill().unwrap();
            child.wait().unwrap();
        }
        assert!(render(&base, &settings, 384, &|| false).is_err());
        assert_eq!(
            render(&base, &settings, 384, &|| false).unwrap().image,
            first.image
        );
        let checks = std::sync::atomic::AtomicUsize::new(0);
        assert!(
            render(&base, &settings, 384, &|| checks
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                > 1)
            .is_err()
        );
        assert_eq!(
            render(&base, &settings, 384, &|| false).unwrap().image,
            first.image
        );
    }
    #[test]
    #[ignore = "requires AE_TEST_EXECUTABLE and AE_PREVIEW_PHOTO pointing to a RAW"]
    fn staged_display_matches_piped_pixels_and_histogram() {
        let source = PathBuf::from(std::env::var_os("AE_PREVIEW_PHOTO").unwrap());
        let settings = Settings { shadows: 21., raw_temperature: Some(4900.), ..Default::default() };
        let temp = tempfile::tempdir().unwrap();
        let output = temp.path().join("frame.png");
        let (expected, _) = raw_preview(&source, 4096, Some(1.1), &settings, &|| false).unwrap();
        let (info, _) = write_raw_display(&source, 4096, Some(1.1), &settings, output.clone(), &|| false, &|| false).unwrap();
        assert_eq!(info.histogram, expected.info.histogram);
        assert!(image::open(&output).unwrap().into_rgba8() == expected.image);
        assert!(write_raw_display(&source, 4096, Some(1.1), &settings, output.clone(), &|| false, &|| false).is_err());
        assert!(image::open(output).unwrap().into_rgba8() == expected.image);
    }

    #[test]
    #[ignore = "requires AE_TEST_EXECUTABLE and AE_PREVIEW_PHOTO pointing to a large RAW"]
    fn noise_histogram_yields_to_the_viewport_without_reopening_the_sensor() {
        let source = PathBuf::from(std::env::var_os("AE_PREVIEW_PHOTO").unwrap());
        let settings = Settings { noise_luma: 18., noise_color: 14., ..Default::default() };
        let rect = Some([240, 210, 795, 507]);
        let tile = |s: &Settings| raw_view(&source, 0, Some(1.1), s, rect, false,
            PreviewSignals { cancelled: &|| false, interrupt: &|| false }).unwrap().0.image;
        let first = tile(&settings);
        let pid = FULL.lock().unwrap().current.as_ref().unwrap().child.id();
        let (started, wait) = mpsc::sync_channel(1);
        // A cached overview may finish in less than one scheduler tick. Coordinate
        // with the viewport request while the background worker owns the lock.
        let start = Instant::now();
        std::thread::scope(|scope| {
            let background = scope.spawn(|| raw_view(&source, 384, Some(1.1), &settings, None, true,
                PreviewSignals { cancelled: &|| false, interrupt: &|| {
                    let _ = started.try_send(());
                    while !WAITING_FOR_DISPLAY.load(Ordering::Relaxed) {
                        assert!(start.elapsed() < Duration::from_secs(5), "viewport did not request the worker");
                        std::thread::yield_now();
                    }
                    false
                }}));
            wait.recv_timeout(Duration::from_secs(5)).unwrap();
            let next = tile(&Settings { noise_luma: 31., ..settings.clone() });
            assert!(background.join().unwrap().is_err(), "histogram blocked the viewport");
            assert!(first != next);
        });
        assert_eq!(FULL.lock().unwrap().current.as_ref().unwrap().child.id(), pid);
        assert!(first == tile(&settings));
    }

    #[test]
    #[ignore = "requires AE_TEST_EXECUTABLE and AE_PREVIEW_PHOTO pointing to a RAW"]
    fn cold_drag_keeps_fast_drafts_and_reuses_the_sensor_on_release() {
        let source = PathBuf::from(std::env::var_os("AE_PREVIEW_PHOTO").unwrap());
        let settings = Settings { exposure: 0.5, ..Default::default() };
        let draft = || raw_view(&source, 384, Some(1.1), &settings, None, true,
            PreviewSignals { cancelled: &|| false, interrupt: &|| false }).unwrap().0.image;
        let display = || raw_preview(&source, 1600, Some(1.1), &settings, &|| false).unwrap().0.image;
        let pid = || FULL.lock().unwrap().current.as_ref().unwrap().child.id();
        clear_workers();
        let started = Instant::now();
        let first = draft();
        let original = pid();
        assert!(!display_ready(&source, &|| false).unwrap());
        assert!(draft() == first);
        let dragged = started.elapsed();
        let settled = display();
        println!("Cold drafts: {dragged:?}, through release: {:?}", started.elapsed());
        assert!(display_loaded(&source));
        assert_eq!(pid(), original);
        assert!(INTERACTIVE.lock().unwrap().current.is_none());
        FULL.lock().unwrap().current = None;
        assert!(display() == settled);
        FULL.lock().unwrap().current = None;
        assert!(raw_preview(&source, 384, Some(1.1), &settings, &|| false).unwrap().0.image == first);
        INTERACTIVE.lock().unwrap().current = None;
    }

    #[test]
    #[ignore = "requires AE_TEST_EXECUTABLE and AE_PREVIEW_PHOTO pointing to a RAW"]
    fn drag_during_display_reuses_the_live_sensor() {
        let source = PathBuf::from(std::env::var_os("AE_PREVIEW_PHOTO").unwrap());
        let settings = Settings::default();
        raw_preview(&source, 1600, Some(1.1), &settings, &|| false).unwrap();
        let display = FULL.lock().unwrap();
        let pid = display.current.as_ref().unwrap().child.id();
        // Release the previous display request only after the draft starts looking for a worker.
        let (started, wait) = mpsc::sync_channel(1);
        let now = Instant::now();
        std::thread::scope(|scope| {
            let draft = scope.spawn(|| raw_view(&source, 384, Some(1.1), &settings, None, true,
                PreviewSignals { cancelled: &|| { let _ = started.try_send(()); false }, interrupt: &|| false }));
            let signal = wait.recv_timeout(Duration::from_secs(5));
            drop(display);
            signal.unwrap();
            let (frame, _) = draft.join().unwrap().unwrap();
            assert_eq!(frame.image.width().max(frame.image.height()), 384);
        });
        println!("Draft during display: {:?}", now.elapsed());
        let full = FULL.lock().unwrap();
        let worker = full.current.as_ref().unwrap();
        assert_eq!(worker.child.id(), pid);
        assert_eq!(worker.loaded.as_ref().unwrap().1, 384);
    }

    #[test]
    #[ignore = "requires AE_TEST_EXECUTABLE and AE_PREVIEW_PHOTO pointing to a RAW"]
    fn superseded_edit_keeps_the_decoder_until_selection_changes() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let source = PathBuf::from(std::env::var_os("AE_PREVIEW_PHOTO").unwrap());
        let settings = Settings::default();
        let render = || raw_preview(&source, 1600, Some(1.1), &settings, &|| false).unwrap().0.image;
        let expected = render();
        let pid = || FULL.lock().unwrap().current.as_ref().map(|worker| worker.child.id());
        let original = pid().unwrap();
        let stale = AtomicBool::new(false);
        let edited = Settings { raw_temperature: Some(5000.), ..settings.clone() };
        // Supersede the edit after it has acquired the worker and started the exchange.
        let result = raw_view(&source, 1600, Some(1.1), &edited, None, false,
            PreviewSignals {
                cancelled: &|| stale.load(Ordering::SeqCst),
                interrupt: &|| { stale.store(true, Ordering::SeqCst); false },
            });
        assert!(result.is_err());
        assert_eq!(pid(), Some(original));
        let started = Instant::now();
        assert!(render() == expected);
        let reused = started.elapsed();

        assert!(raw_view(&source, 1600, Some(1.1), &edited, None, false,
            PreviewSignals { cancelled: &|| false, interrupt: &|| true }).is_err());
        assert_eq!(pid(), None);
        let started = Instant::now();
        assert!(render() == expected);
        println!("Next 1600px frame after retaining the RAW decoder: {reused:?}, after restarting: {:?}", started.elapsed());
    }

    #[test]
    #[ignore = "requires AE_TEST_EXECUTABLE, AE_PREVIEW_PHOTO and three idle minutes"]
    fn idle_raw_worker_exits_and_resumes_with_identical_pixels() {
        let source = PathBuf::from(std::env::var_os("AE_PREVIEW_PHOTO").unwrap());
        let render = || raw_preview(&source, 1600, None, &Settings::default(), &|| false).unwrap().0.image;
        let first = render();
        let pid = FULL.lock().unwrap().current.as_ref().unwrap().child.id();
        println!("warm RAW worker PID {pid}");
        let start = FULL.lock().unwrap().idle_since.unwrap();
        while FULL.lock().unwrap().current.is_some() {
            assert!(start.elapsed() < KEEP_WARM + Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(start.elapsed() >= KEEP_WARM);
        assert_eq!(render(), first);
    }

    #[test]
    fn prepared_reader_validates_samples_dimensions_and_complete_payload() {
        let info = BaseInfo {
            grain_seed: 0,
            lens_profiles: Vec::new(),
            auto_ca_supported: None,
            camera_saturation: None,
            native_source: Some(PathBuf::from("photo.raf")),
            raw: None,
            raster_wb_temperature: None,
            width: 1,
            height: 1,
            source_width: 1,
            source_height: 1,
            source_kind: "raw-fast-linear".into(),
            color_note: String::new(),
        };
        let bytes: Vec<u8> = [0.25f32, -0.1, 1.5, 1.]
            .into_iter()
            .flat_map(f32::to_le_bytes)
            .collect();
        let base = read_base(&mut bytes.as_slice(), info.clone(), 16).unwrap();
        assert_eq!(base.pixels.as_raw(), &[0.25, -0.1, 1.5, 1.]);
        assert!(read_base(&mut &bytes[..12], info.clone(), 16).is_err());
        assert!(read_base(&mut bytes.as_slice(), info.clone(), 12).is_err());
        for values in [[f32::NAN, 0., 0., 1.], [0., 0., 0., 1.1]] {
            let bytes: Vec<u8> = values.into_iter().flat_map(f32::to_le_bytes).collect();
            assert!(read_base(&mut bytes.as_slice(), info.clone(), 16).is_err());
        }
        let frame = Header {
            base: Some(info.clone()),
            info: Some(RenderInfo { mask_crop: None, width: 1, height: 1, histogram: Default::default(),
                clipped_shadows: 0, clipped_highlights: 0, elapsed_ms: 0. }),
            error: None,
            bytes: 4,
        };
        let mut wire = serde_json::to_vec(&frame).unwrap();
        wire.extend_from_slice(b"\nRGB"); // Worker stopped before the alpha byte.
        let error = read_frame(&mut wire.as_slice()).err().unwrap();
        assert_eq!(error.downcast_ref::<std::io::Error>().unwrap().kind(), std::io::ErrorKind::UnexpectedEof);
        let source_error = br#"{"error":"failed to fill whole buffer","bytes":0}
"#;
        assert!(read_frame(&mut source_error.as_slice()).err().unwrap().downcast_ref::<std::io::Error>().is_none());
        let mut huge = info;
        huge.width = u32::MAX;
        huge.height = u32::MAX;
        assert!(read_base(&mut bytes.as_slice(), huge, 16).is_err());
    }
    #[test]
    #[ignore = "requires a staged AE_TEST_EXECUTABLE, AE_PREVIEW_PHOTO and AE_SECOND_PREVIEW_PHOTO"]
    fn import_worker_recovers_and_matches_a_fresh_decoder() {
        let source = PathBuf::from(std::env::var_os("AE_PREVIEW_PHOTO").unwrap());
        begin_batch();
        let pixels = || library(&source, &Settings::default(), None, &|| false, &|| false).unwrap();
        let (expected, _, _) = pixels().unwrap();
        IMPORT.with_borrow_mut(|slot| {
            let child = &mut slot.as_mut().unwrap().child;
            child.kill().unwrap();
            child.wait().unwrap();
        });
        assert_eq!(pixels().unwrap().0, expected, "recover the interrupted photo in the same import");
        let next = PathBuf::from(std::env::var_os("AE_SECOND_PREVIEW_PHOTO").unwrap());
        assert!(std::fs::read(&next).unwrap() != std::fs::read(&source).unwrap(), "Expected two distinct RAWs");
        let (recovered, _, profile) = library(&next, &Settings::default(), None, &|| false, &|| false).unwrap().unwrap();
        let base = engine::prepare(&next, 1600).unwrap();
        assert_eq!(profile, base.info.camera_profile());
        let fresh = engine::render(&base, &Settings::default(), &|| false).unwrap();
        assert_eq!(recovered, image::DynamicImage::ImageRgba8(fresh.image).into_rgb8());
        assert_eq!(pixels().unwrap().0, expected);
        // A RAW between two reads of the same raster must release the previous raster's pixels.
        let fixture = tempfile::tempdir().unwrap();
        let raster = fixture.path().join("test.png");
        let replacement = fixture.path().join("replacement.png");
        for (path, color) in [(&raster, [240, 10, 10]), (&replacement, [10, 10, 240])] {
            image::RgbImage::from_pixel(32, 32, image::Rgb(color)).save(path).unwrap();
        }
        let length = raster.metadata().unwrap().len().max(replacement.metadata().unwrap().len());
        for path in [&raster, &replacement] {
            std::fs::File::options().write(true).open(path).unwrap().set_len(length).unwrap();
        }
        let modified = raster.metadata().unwrap().modified().unwrap();
        let raster_pixels = || library(&raster, &Settings::default(), None, &|| false, &|| false).unwrap().unwrap().0;
        let red = raster_pixels();
        pixels().unwrap();
        std::fs::File::options().write(true).open(&replacement).unwrap().set_modified(modified).unwrap();
        std::fs::rename(replacement, &raster).unwrap();
        let blue = raster_pixels();
        assert_ne!(red, blue);
        assert!(blue.get_pixel(0, 0)[2] > blue.get_pixel(0, 0)[0]);
        assert!(
            library(&source, &Settings::default(), None, &|| true, &|| false)
                .unwrap()
                .is_err()
        );
        assert_eq!(pixels().unwrap().0, expected);
    }

    #[test]
    #[ignore = "requires AE_TEST_EXECUTABLE and AE_PREVIEW_PHOTO pointing to a RAW"]
    fn idle_draft_is_reused_on_release_without_waiting_for_a_busy_slot() {
        let source = PathBuf::from(std::env::var_os("AE_PREVIEW_PHOTO").unwrap()).canonicalize().unwrap();
        clear_workers();
        let gain = Some(1.1);
        let settings = Settings::default();
        warm_interactive(&source, &settings, None, || gain, &|| false).unwrap();
        let pid = {
            let mut display = FULL.lock().unwrap();
            let draft = INTERACTIVE.lock().unwrap();
            display.take_selected(&source);
            assert!(display.current.is_none());
            draft.current.as_ref().unwrap().child.id()
        };
        let (frame, _) = raw_preview(&source, 1600, gain, &settings, &|| false).unwrap();
        assert!(INTERACTIVE.lock().unwrap().current.is_none());
        assert_eq!(FULL.lock().unwrap().current.take().unwrap().child.id(), pid);
        let (fresh, _) = raw_preview(&source, 1600, gain, &settings, &|| false).unwrap();
        assert!(frame.image == fresh.image);
        FULL.lock().unwrap().current = None;
    }

    #[test]
    #[ignore = "requires AE_TEST_EXECUTABLE and AE_PREVIEW_PHOTO pointing to a RAW"]
    fn selected_import_keeps_the_display_sensor_and_matches_a_fresh_edit() {
        let source = PathBuf::from(std::env::var_os("AE_PREVIEW_PHOTO").unwrap()).canonicalize().unwrap();
        clear_workers();
        let settings = Settings::default();
        let gain = Some(1.1);
        begin_batch();
        let (rgb, _, _) = library(&source, &settings, gain, &|| false, &|| true).unwrap().unwrap();
        warm_interactive(&source, &settings, None, || panic!("already decoded"), &|| false).unwrap();
        let pid = INTERACTIVE.lock().unwrap().current.as_ref().unwrap().child.id();
        // Even an otherwise identical file must not be reused after replacement.
        {
            let mut full = FULL.lock().unwrap();
            let id = INTERACTIVE.lock().unwrap().current.as_mut().unwrap().source_id.replace("stale".into());
            full.take_selected(&source);
            assert!(full.current.is_none());
            INTERACTIVE.lock().unwrap().current.as_mut().unwrap().source_id = id;
        }
        let started = Instant::now();
        let (display, _) = try_prefetch_selected(&source, gain, &settings, &|| false).unwrap().unwrap();
        println!("Display after selected import: {:?}", started.elapsed());
        assert!(INTERACTIVE.lock().unwrap().current.is_none());
        assert_eq!(FULL.lock().unwrap().current.as_ref().unwrap().child.id(), pid);
        assert!(openroom_media::into_preview_rgb(display.image).unwrap() == rgb);
        let edit = Settings { raw_temperature: Some(5100.), exposure: 0.5, ..settings };
        let (actual, _) = raw_preview(&source, 2560, gain, &edit, &|| false).unwrap();
        assert_eq!(FULL.lock().unwrap().current.take().unwrap().child.id(), pid);
        let (expected, _) = raw_preview(&source, 2560, gain, &edit, &|| false).unwrap();
        assert!(actual.image == expected.image);
        FULL.lock().unwrap().current = None;
    }

    #[test]
    #[ignore = "requires the shipped worker and two RAW fixtures"]
    fn selected_import_and_return_preserve_interactive_pixels() {
        let photo = |var| PathBuf::from(std::env::var_os(var).unwrap()).canonicalize().unwrap();
        let a = photo("AE_PREVIEW_PHOTO");
        let b = photo("AE_SECOND_PREVIEW_PHOTO");
        let edit = Settings { exposure: 0.5, ..Default::default() };
        clear_workers();
        begin_batch();
        library(&a, &Settings::default(), None, &|| false, &|| true).unwrap().unwrap();
        let gain = None;
        let active_pid = || INTERACTIVE.lock().unwrap().current.as_ref().unwrap().child.id();
        let pid = active_pid();
        let (first, _) = raw_preview(&a, 384, gain, &edit, &|| false).unwrap();
        assert_eq!(active_pid(), pid);
        let mut input = raw_request(a.clone(), 384, gain, &edit);
        let Response::Rendered(reference, _) = exchange(&mut None, false, &mut input, None, &|| false).unwrap()
            else { panic!("Expected a fresh interactive frame") };
        assert_eq!(first.image, reference.image);
        let headroom = crate::preview_queue::raw_cache_headroom();
        raw_preview(&b, 384, None, &edit, &|| false).unwrap();
        let (returned, _) = raw_preview(&a, 384, gain, &edit, &|| false).unwrap();
        assert_eq!(returned.image, reference.image);
        if headroom && crate::preview_queue::raw_cache_headroom() { assert_eq!(active_pid(), pid); }
    }

    #[test]
    fn framed_reader_rejects_missing_mismatched_and_oversized_frames() {
        for bytes in [
            b"".as_slice(),
            b"{\"info\":null,\"error\":null,\"bytes\":0}\n",
            b"not-json\n",
        ] {
            assert!(read_frame(&mut std::io::Cursor::new(bytes)).is_err());
        }
        let info = RenderInfo {
            mask_crop: None,
            width: 2,
            height: 1,
            histogram: std::array::from_fn(|_| vec![0; 256]),
            clipped_shadows: 0,
            clipped_highlights: 0,
            elapsed_ms: 0.,
        };
        let mut bytes = serde_json::to_vec(&Header {
            base: Some(serde_json::from_value(serde_json::json!({
                "width": 2, "height": 1, "source_width": 2, "source_height": 1,
                "source_kind": "test", "color_note": ""
            })).unwrap()),
            info: Some(info),
            error: None,
            bytes: 8,
        })
        .unwrap();
        bytes.extend_from_slice(b"\n12345678");
        let Response::Rendered(frame, _) = read_frame(&mut std::io::Cursor::new(bytes)).unwrap()
        else {
            panic!("Expected rendered frame");
        };
        assert_eq!(frame.image.dimensions(), (2, 1));
    }
}
