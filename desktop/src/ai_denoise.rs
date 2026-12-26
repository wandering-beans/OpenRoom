//! A trial owns its private files until the user accepts or discards it.
use crate::{AppState, Reply, media, work};
use openroom_develop::Settings;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tauri::State;
#[cfg(ai_denoise)]
use {crate::develop, openroom_develop::CameraProfileKey, std::path::Path};

#[cfg(ai_denoise)]
mod bayer;
#[cfg(all(ai_denoise, target_os = "macos"))]
pub(crate) mod coreml_cache;
const PIXEL_CACHE: &str = "analytic.u16";
const BEFORE_PROFILE: &str = "before.json";
pub const SUPPORTED: bool = cfg!(ai_denoise);

struct Candidate {
    id: i64,
    key: PathBuf,
    directory: tempfile::TempDir,
    settings: Settings,
}

struct Trial {
    token: String,
    cancelled: Arc<AtomicBool>,
    candidate: Option<Candidate>,
}
impl Drop for Trial {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

#[derive(Default, Clone)]
pub struct DenoiseState {
    trial: Arc<Mutex<Option<Trial>>>,
    worker: Arc<Mutex<()>>,
}

impl DenoiseState {
    pub(crate) fn is_busy(&self) -> bool {
        self.worker.try_lock().is_err()
    }

    pub(crate) fn separate_trial(&self) -> Self {
        Self { worker: self.worker.clone(), trial: Default::default() }
    }
    pub(crate) fn comparison(&self, token: &str, after: bool) -> Result<Vec<u8>> {
        let guard = self.trial.lock().unwrap();
        let candidate = guard.as_ref().filter(|trial| trial.token == token)
            .and_then(|trial| trial.candidate.as_ref()).context("Denoise trial not found")?;
        Ok(std::fs::read(candidate.directory.path().join(if after { "after.png" } else { "before.png" }))?)
    }
    pub(crate) fn discard(&self, token: &str) -> bool {
        let mut trial = self.trial.lock().unwrap();
        if trial.as_ref().is_some_and(|trial| trial.token == token) { trial.take(); true } else { false }
    }
    pub(crate) fn discard_candidate(&self, id: i64, token: &str) -> Result<()> {
        let mut trial = self.trial.lock().unwrap();
        ensure!(trial.as_ref().is_some_and(|t| t.token == token && t.candidate.as_ref().is_some_and(|c| c.id == id)),
            "No completed denoise trial for this photo");
        trial.take();
        Ok(())
    }
    pub fn shutdown(&self) {
        self.trial.lock().unwrap().take();
    }
}

#[test]
fn update_guard_sees_denoise_work_from_either_interface() {
    let desktop = DenoiseState::default();
    let mcp = desktop.separate_trial();
    for source in [&desktop, &mcp] {
        let work = source.worker.lock().unwrap();
        assert!(desktop.is_busy());
        drop(work);
        assert!(!desktop.is_busy());
    }
}

#[derive(Deserialize, Serialize)]
pub struct Metrics {
    provider: String,
    tiles: usize,
    denoise_ms: u64,
    peak_rss_bytes: Option<u64>,
    swap_delta_bytes: Option<i64>,
}
#[derive(Serialize)]
pub struct Comparison {
    before: PathBuf,
    after: PathBuf,
    pub(crate) metrics: Metrics,
}

fn current(state: &AppState, id: i64) -> Result<crate::RenderRequest> {
    state.with_catalog(|catalog| state.original(catalog, id))
}

fn ai_settings(mut settings: Settings) -> Settings {
    settings.noise_luma = 0.;
    settings.noise_color = 0.;
    settings
}

#[tauri::command]
pub async fn preview_ai_denoise(
    state: State<'_, AppState>,
    denoise: State<'_, DenoiseState>,
    id: i64,
    token: String,
    previous_token: Option<String>,
    strength: Option<u8>,
    settings: Settings,
) -> Reply<Comparison> {
    let state = (*state).clone();
    let denoise = (*denoise).clone();
    let input = TrialRequest { id, token, previous_token, strength: strength.unwrap_or(100), settings };
    work(move || preview_trial(&state, &denoise, input, Arc::new(AtomicBool::new(false)))).await
}

pub(crate) struct TrialRequest {
    pub id: i64,
    pub token: String,
    pub previous_token: Option<String>,
    pub strength: u8,
    pub settings: Settings,
}

pub(crate) fn preview_trial(state: &AppState, denoise: &DenoiseState, input: TrialRequest,
    cancelled: Arc<AtomicBool>) -> Result<Comparison> {
    let TrialRequest { id, token, previous_token, strength, settings } = input;
    ensure!(strength <= 100 && SUPPORTED && token.len() == 36, "Unsupported denoise request");
    let previous = {
        let mut trial = denoise.trial.lock().unwrap();
        let previous = trial.as_mut()
            .filter(|t| Some(&t.token) == previous_token.as_ref())
            .and_then(|t| t.candidate.take());
        *trial = Some(Trial { token: token.clone(), cancelled: cancelled.clone(), candidate: None });
        previous
    };
    {
        let _worker = denoise.worker.lock().unwrap();
        let obsolete = || cancelled.load(Ordering::Acquire);
        ensure!(!obsolete(), "Cancelled");
        settings.validate()?;
        state.library.with_private_workspace(|| {
            let request = current(state, id)?;
            ensure!(
                openroom_media::is_raw(&request.source),
                "ノイズ除去にはBayerまたはX-Trans配列のRAWが必要です。"
            );
            let directory = tempfile::Builder::new()
                .prefix("ai-denoise-")
                .tempdir_in(&state.cache)?;
            let path = directory.path();
            if let Some(prior) = previous.filter(|prior| prior.id == id && prior.key == request.image) {
                // Transfer only reusable files; each result gets a fresh URL in the WebView.
                let reuse = |name: &str| std::fs::rename(prior.directory.path().join(name), path.join(name));
                let _ = reuse(PIXEL_CACHE);
                if prior.settings == settings && reuse(BEFORE_PROFILE).is_ok() {
                    let _ = reuse("before.png");
                }
            }
            std::fs::write(path.join("settings.json"), settings.catalog_recipe()?)?;
            let mut command = std::process::Command::new(media::worker_executable()?);
            // This one-shot worker renders both previews after freeing its RAW
            // buffers. Let macOS reclaim those large blocks between stages.
            #[cfg(target_os = "macos")]
            if std::env::var_os("MallocLargeCache").is_none() {
                command.env("MallocLargeCache", "0");
            }
            command
                .arg("--ai-denoise-session")
                .arg(&request.source)
                .arg(path)
                .arg("analytic")
                .arg(strength.to_string());
            let metrics =
                media::run_worker_with_timeout(command, None, &obsolete, Duration::from_secs(900))?;
            ensure!(
                current(state, id)?.image == request.image,
                "生成中に原本が変更されました。"
            );
            let comparison = Comparison {
                before: path.join("before.png"),
                after: path.join("after.png"),
                metrics,
            };
            let mut guard = denoise.trial.lock().unwrap();
            let trial = guard
                .as_mut()
                .filter(|trial| trial.token == token && !obsolete())
                .context("Cancelled")?;
            trial.candidate = Some(Candidate {
                id,
                key: request.image,
                directory,
                settings,
            });
            Ok(comparison)
        })
    }
}

#[tauri::command]
pub async fn discard_ai_denoise(denoise: State<'_, DenoiseState>, token: String) -> Reply<()> {
    let state = (*denoise).clone();
    work(move || {
        state.discard(&token);
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn accept_ai_denoise(
    state: State<'_, AppState>,
    denoise: State<'_, DenoiseState>,
    id: i64,
    token: String,
) -> Reply<i64> {
    let state = (*state).clone();
    let denoise = (*denoise).clone();
    work(move || accept_trial(&state, &denoise, id, &token)).await
}

pub(crate) fn accept_trial(state: &AppState, denoise: &DenoiseState, id: i64, token: &str) -> Result<i64> {
    state.library.with_private_workspace(|| {
        let mut guard = denoise.trial.lock().unwrap();
        let candidate = guard
            .as_ref()
            .filter(|trial| trial.token == token)
            .and_then(|trial| trial.candidate.as_ref())
            .filter(|candidate| candidate.id == id)
            .context("比較結果が見つかりません。もう一度実行してください。")?;
        let copy = state.with_catalog(|catalog| {
            let request = state.original(catalog, id)?;
            ensure!(
                request.image == candidate.key,
                "プレビューの生成後に原本が変更されました。"
            );
            catalog.save_denoised_copy(
                id,
                &request.source,
                &candidate.directory.path().join("result.dng"),
                &ai_settings(candidate.settings.clone()).catalog_recipe()?,
            )
        })?;
        guard.take();
        Ok(copy)
    })
}

#[cfg(ai_denoise)]
pub fn run_worker(
    source: &Path,
    directory: &Path,
    crop: bool,
    strength: u8,
    session: bool,
) -> Result<()> {
    use std::time::Instant;
    #[cfg(target_os = "macos")]
    fn swap_used() -> Option<i64> {
        let mut swap = std::mem::MaybeUninit::<libc::xsw_usage>::uninit();
        let mut size = size_of::<libc::xsw_usage>();
        // The kernel writes this fixed-size structure on success.
        unsafe {
            (libc::sysctlbyname(
                c"vm.swapusage".as_ptr(),
                swap.as_mut_ptr().cast(),
                &mut size,
                std::ptr::null_mut(),
                0,
            ) == 0
                && size == size_of::<libc::xsw_usage>())
            .then(|| swap.assume_init().xsu_used as i64)
        }
    }
    #[cfg(target_os = "linux")]
    fn swap_used() -> Option<i64> {
        let info = std::fs::read_to_string("/proc/meminfo").ok()?;
        let kib = |key| {
            info.lines()
                .find_map(|line| line.strip_prefix(key))?
                .split_whitespace()
                .next()?
                .parse::<i64>()
                .ok()
        };
        Some((kib("SwapTotal:")? - kib("SwapFree:")?) * 1024)
    }
    #[cfg(target_os = "windows")]
    fn swap_used() -> Option<i64> {
        None
    }
    let swap = swap_used();
    let start = Instant::now();
    let result = directory.join("result.dng");
    let cache = session.then(|| directory.join(PIXEL_CACHE));
    let settings = if crop {
        None
    } else {
        let settings: Settings =
            serde_json::from_slice(&std::fs::read(directory.join("settings.json"))?)?;
        settings.validate()?;
        Some(settings)
    };
    // Only the rendered comparison depends on the installed camera profile.
    let mut before_profile = if session && directory.join("before.png").is_file() {
        std::fs::read(directory.join(BEFORE_PROFILE)).ok()
            .and_then(|bytes| serde_json::from_slice::<CameraProfileKey>(&bytes).ok())
            .filter(CameraProfileKey::is_current)
    } else {
        None
    };
    // Both views need the same sensor bounds, orientation and lens correction at 1:1.
    let reference_dir = if !crop && before_profile.is_none() && (session || strength != 0) {
        Some(tempfile::tempdir_in(directory)?)
    } else {
        None
    };
    let reference = reference_dir.as_ref().filter(|_| strength != 0)
        .map(|d| d.path().join("original.dng"));
    let (provider, preview) = bayer::denoise(
        source, &result, crop, strength, cache.as_deref(),
        reference.as_deref().zip(settings.as_ref()),
    )?;
    let denoise_ms = start.elapsed().as_millis() as u64;
    if let Some(settings) = settings {
        for (path, recipe, name) in [
            (reference.as_deref().unwrap_or(&result), settings.clone(), "before.png"),
            (preview.as_deref().unwrap_or(&result), ai_settings(settings), "after.png"),
        ] {
            let before = name == "before.png";
            if before && before_profile.is_some() {
                continue;
            }
            let saved = if preview.as_deref() == Some(path) { &result } else { path };
            let regular = || develop::render_source_preview(saved, 0, &recipe, None, &|| false)
                .map(|(frame, base)| (frame, base.camera_profile()));
            let (frame, profile) = if session {
                openroom_develop::render_dng_comparison(path, saved, &recipe).or_else(|_| regular())?
            } else {
                regular()?
            };
            if path != result {
                // Release each disposable DNG before encoding its full-size PNG.
                // The owning temp guard retries cleanup if the decoder still has it open.
                let _ = std::fs::remove_file(path);
            }
            let _encode = openroom_develop::timing::start("denoise-png");
            if before {
                before_profile = profile;
            } else {
                ensure!(before_profile == profile, "Camera profile changed during denoise comparison");
            }
            if session && before && let Some(dir) = &reference_dir {
                let scratch = dir.path();
                openroom_media::write_preview(&scratch.join(name), &frame.image)?;
                std::fs::write(scratch.join(BEFORE_PROFILE), serde_json::to_vec(&before_profile)?)?;
                for file in [name, BEFORE_PROFILE] {
                    std::fs::rename(scratch.join(file), directory.join(file))?;
                }
            } else {
                openroom_media::write_preview(&directory.join(name), &frame.image)?;
            }
        }
    }
    #[cfg(target_os = "macos")]
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
    // Darwin reports ru_maxrss in bytes. This includes both full-resolution renders.
    #[cfg(target_os = "macos")]
    let peak_rss_bytes = unsafe {
        (libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) == 0)
            .then(|| usage.assume_init().ru_maxrss as u64)
    };
    #[cfg(target_os = "linux")]
    let peak_rss_bytes = std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status
                .lines()
                .find_map(|line| line.strip_prefix("VmHWM:"))?
                .split_whitespace()
                .next()?
                .parse::<u64>()
                .ok()?
                .checked_mul(1024)
        });
    #[cfg(target_os = "windows")]
    let peak_rss_bytes = {
        use windows::Win32::System::{
            ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
            Threading::GetCurrentProcess,
        };
        let mut usage = PROCESS_MEMORY_COUNTERS::default();
        let size = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut usage, size) }
            .ok()
            .map(|()| usage.PeakWorkingSetSize as u64)
    };
    println!(
        "{}",
        serde_json::to_string(&Metrics {
            tiles: 0,
            denoise_ms,
            provider: provider.into(),
            peak_rss_bytes,
            swap_delta_bytes: swap.zip(swap_used()).map(|(before, after)| after - before)
        })?
    );
    Ok(())
}
