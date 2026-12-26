//! Edited library images are released only when the selected photo changes.
use crate::{AppState, Catalog, Reply};
use std::sync::{
    Mutex,
    atomic::{AtomicI64, AtomicUsize, Ordering},
};
use std::time::{Duration, Instant};
use tauri::{Emitter, State};

#[derive(Default)]
struct Worker {
    running: bool,
    warned: Option<(i64, i64)>,
}

pub struct Updates {
    pub active: AtomicI64,
    pub editor: AtomicI64,
    pub generation: AtomicUsize,
    last_input: Mutex<Instant>,
    worker: Mutex<Worker>,
    selection: AtomicUsize,
    foreground: AtomicUsize,
}
impl Default for Updates {
    fn default() -> Self {
        Self {
            active: AtomicI64::new(0),
            editor: AtomicI64::new(0),
            generation: AtomicUsize::new(0),
            last_input: Mutex::new(Instant::now()),
            worker: Mutex::default(),
            selection: AtomicUsize::new(0),
            foreground: AtomicUsize::new(0),
        }
    }
}
pub struct Foreground<'a>(&'a Updates);
impl Drop for Foreground<'_> {
    fn drop(&mut self) {
        self.0.interrupt();
        self.0.foreground.fetch_sub(1, Ordering::SeqCst);
    }
}
impl Updates {
    pub fn foreground(&self) -> Foreground<'_> {
        self.foreground.fetch_add(1, Ordering::SeqCst);
        self.interrupt();
        Foreground(self)
    }
    pub(crate) fn rendering(&self) -> bool {
        self.foreground.load(Ordering::SeqCst) > 0
    }
    pub(crate) fn busy(&self) -> bool {
        self.busy_for(Duration::from_secs(1))
    }
    pub(crate) fn busy_for(&self, quiet: Duration) -> bool {
        self.rendering() || self.last_input.lock().unwrap().elapsed() < quiet
    }
    pub fn interrupt(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        *self.last_input.lock().unwrap() = Instant::now();
    }
}

#[tauri::command]
pub async fn set_preview_photo(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    id: i64,
) -> Reply<()> {
    let copied = (*state).clone();
    let selection = state.library.updates.selection.fetch_add(1, Ordering::SeqCst) + 1;
    state.catalog_work(move |catalog| {
        let updates = &copied.library.updates;
        if selection != updates.selection.load(Ordering::SeqCst) { return Ok(()); }
        catalog.require_photo(id)?;
        let mut worker = updates.worker.lock().unwrap();
        if selection != updates.selection.load(Ordering::SeqCst)
            || updates.active.load(Ordering::SeqCst) == id
        {
            return Ok(());
        }
        updates.interrupt();
        catalog.release_preview_updates(id)?;
        updates.active.store(id, Ordering::SeqCst);
        if worker.running || !catalog.has_pending_preview_updates()? { return Ok(()); }
        worker.running = true;
        drop(worker);
        std::thread::spawn(move || {
            let result = drain(&copied, |id| { let _ = app.emit("library-preview-updated", id); });
            if let Err(error) = result {
                let _ = app.emit("library-preview-failed", format!("設定は保存済みです。一覧画像の更新を保留しました。\n{error}"));
            }
        });
        Ok(())
    }).await
}
pub(crate) fn drain(state: &AppState, updated: impl Fn(i64)) -> anyhow::Result<()> {
    match drain_pending(state, updated) {
        Ok(None) => Ok(()),
        Ok(Some(error)) => Err(error),
        Err(error) => {
            state.library.updates.worker.lock().unwrap().running = false;
            Err(error)
        }
    }
}

fn drain_pending(state: &AppState, updated: impl Fn(i64)) -> anyhow::Result<Option<anyhow::Error>> {
    let mut after = 0;
    let mut failure = None;
    let mut deferred = None;
    let mut retried = false;
    let mut selection = state.library.updates.active.load(Ordering::SeqCst);
    let catalog = Catalog::open_existing(&state.db)?;
    loop {
        let mut worker = state.library.updates.worker.lock().unwrap();
        let active = state.library.updates.active.load(Ordering::SeqCst);
        if selection != active {
            selection = active;
            after = 0;
            failure = None;
            deferred = None;
            retried = false;
        }
        let jobs = catalog.pending_preview_updates_after(after)?;
        if jobs.is_empty() {
            if failure.is_none() && deferred != worker.warned {
                // Give temporary locks one retry, after processing all other photos.
                if deferred.is_some() && !retried {
                    drop(worker);
                    retried = true;
                    after = 0;
                    deferred = None;
                    std::thread::sleep(Duration::from_millis(250));
                    continue;
                }
                if let Some((id, revision)) = deferred
                    && catalog.preview_update(id)? == Some((revision, true))
                {
                    let name = catalog.detail(id)?.item.name;
                    failure = Some(anyhow::anyhow!(
                        "原本を開けません。保存場所とアクセス権を確認し、ライブラリで「再読み込み」を押してください：{name}"
                    ));
                }
                worker.warned = deferred;
            }
            worker.running = false;
            return Ok(failure);
        }
        drop(worker);
        for (id, revision) in jobs {
            while state.library.updates.busy() {
                std::thread::sleep(Duration::from_millis(100));
            }
            if catalog.preview_update(id)? != Some((revision, true)) {
                continue;
            }
            if state.library.updates.active.load(Ordering::SeqCst) == id {
                continue;
            }
            let generation = state.library.updates.generation.load(Ordering::SeqCst);
            let cancelled =
                || state.library.updates.generation.load(Ordering::SeqCst) != generation;
            let result = state.library.generate(state, id, &cancelled, true);
            if cancelled() {
                continue;
            }
            let result = result.and_then(|_| {
                Ok(catalog.preview_snapshot(id)?.is_some_and(|photo| {
                    photo.record.is_some_and(|record| record.stamp == photo.stamp && record.data.is_some())
                }))
            });
            if matches!(result, Ok(true)) {
                if catalog.complete_preview_update(id, revision)? {
                    updated(id);
                }
                continue;
            }
            if cancelled() || catalog.preview_update(id)? != Some((revision, true)) {
                continue;
            }
            after = id;
            // A stale cache alone does not mean the original is inaccessible.
            if (!retried && matches!(result, Ok(false)))
                || catalog.source_path(id).is_err_and(|error| error.is::<std::io::Error>())
            {
                deferred.get_or_insert((id, revision));
            } else {
                failure = Some(result.err().unwrap_or_else(|| {
                    anyhow::anyhow!("一覧画像が最新の編集内容と一致しません。")
                }));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn long_foreground_render_keeps_background_work_waiting() {
        let updates = Updates::default();
        let render = updates.foreground();
        *updates.last_input.lock().unwrap() = Instant::now() - Duration::from_secs(2);
        assert!(updates.busy());
        assert!(updates.busy_for(Duration::from_millis(150)));
        let generation = updates.generation.load(Ordering::SeqCst);
        drop(render);
        assert!(updates.busy());
        assert!(updates.generation.load(Ordering::SeqCst) > generation);
        *updates.last_input.lock().unwrap() = Instant::now() - Duration::from_millis(300);
        assert!(!updates.busy_for(Duration::from_millis(150)));
        assert!(updates.busy());
        *updates.last_input.lock().unwrap() = Instant::now() - Duration::from_secs(2);
        assert!(!updates.busy());
    }
}
