use anyhow::{Result, bail, ensure};
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};
use tauri::Emitter;

#[derive(Clone, Serialize)]
pub struct Job {
    pub id: String,
    pub kind: String,
    pub status: String,
    pub progress: Value,
    pub result: Option<Value>,
    pub error: Option<String>,
    #[serde(skip)]
    pub cancel: Arc<AtomicBool>,
}
impl Job {
    fn request_cancel(&self, batch_cancel: Option<&AtomicBool>) {
        self.cancel.store(true, Ordering::SeqCst);
        // The scan and its preview workers poll the shared batch flag between progress events.
        if self.kind == "scan" && self.status == "running"
            && let Some(flag) = batch_cancel
        {
            flag.store(true, Ordering::SeqCst);
        }
    }
}
pub struct Jobs {
    entries: Mutex<BTreeMap<String, Job>>,
    next: AtomicU64,
    session: u64,
}
impl Default for Jobs {
    fn default() -> Self {
        Self { entries: Mutex::default(), next: AtomicU64::new(0), session: rand::random() }
    }
}
impl Jobs {
    pub fn list(&self) -> Vec<Job> {
        self.entries.lock().unwrap().values().cloned().collect()
    }
    pub fn get(&self, id: &str) -> Result<Job> {
        self.entries
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("Job not found"))
    }
    pub fn cancel(&self, id: &str, batch_cancel: &AtomicBool) -> Result<Job> {
        let entries = self.entries.lock().unwrap();
        let job = entries
            .get(id)
            .ok_or_else(|| anyhow::anyhow!("Job not found"))?;
        job.request_cancel(Some(batch_cancel));
        Ok(job.clone())
    }
    pub fn cancel_all(&self, batch_cancel: Option<&AtomicBool>) {
        for job in self.entries.lock().unwrap().values() {
            job.request_cancel(batch_cancel);
        }
    }
    pub fn running(&self) -> bool {
        self.entries
            .lock()
            .unwrap()
            .values()
            .any(|job| job.status == "running")
    }
    pub fn progress(&self, id: &str, value: Value, app: Option<&tauri::AppHandle>) {
        let mut entries = self.entries.lock().unwrap();
        if let Some(job) = entries.get_mut(id) {
            job.progress = value;
            if let Some(app) = app {
                let _ = app.emit("mcp-job", &*job);
            }
        }
    }
    pub fn start(
        self: &Arc<Self>,
        kind: &str,
        app: Option<tauri::AppHandle>,
        action: impl FnOnce(Arc<AtomicBool>, String) -> Result<Value> + Send + 'static,
    ) -> Result<Job> {
        self.start_with_batch(kind, app, None, action)
    }
    pub fn start_with_batch(
        self: &Arc<Self>,
        kind: &str,
        app: Option<tauri::AppHandle>,
        batch: Option<tokio::sync::OwnedMutexGuard<()>>,
        action: impl FnOnce(Arc<AtomicBool>, String) -> Result<Value> + Send + 'static,
    ) -> Result<Job> {
        let mut entries = self.entries.lock().unwrap();
        ensure!(
            !entries
                .values()
                .any(|job| job.kind == kind && job.status == "running"),
            "This job is already running"
        );
        if entries.len() >= 100 {
            let oldest = entries
                .iter()
                .find(|(_, job)| job.status != "running")
                .map(|(id, _)| id.clone());
            if let Some(id) = oldest {
                entries.remove(&id);
            } else {
                bail!("Too many active jobs");
            }
        }
        // A CLI started after an app restart must not wait for or cancel an unrelated job.
        let id = format!("job-{:016x}-{:016}", self.session, self.next.fetch_add(1, Ordering::SeqCst) + 1);
        let job = Job {
            id: id.clone(),
            kind: kind.into(),
            status: "running".into(),
            progress: Value::Null,
            result: None,
            error: None,
            cancel: Arc::new(AtomicBool::new(false)),
        };
        entries.insert(id.clone(), job.clone());
        drop(entries);
        let jobs = self.clone();
        let cancel = job.cancel.clone();
        tokio::spawn(async move {
            let worker_cancel = cancel.clone();
            let worker_id = id.clone();
            let result =
                tokio::task::spawn_blocking(move || action(worker_cancel, worker_id)).await;
            let result = result
                .map_err(anyhow::Error::from)
                .and_then(|result| result);
            let mut entries = jobs.entries.lock().unwrap();
            let job = entries.get_mut(&id).expect("Running jobs are retained");
            job.status = if cancel.load(Ordering::SeqCst) {
                "cancelled"
            } else if result.is_ok() {
                "completed"
            } else {
                "failed"
            }
            .into();
            match result {
                Ok(value) => job.result = Some(value),
                Err(error) => job.error = Some(format!("{error:#}")),
            }
            // A waiting GUI batch can reuse the cancellation flag once the scan is terminal.
            drop(batch);
            if let Some(app) = app {
                let _ = app.emit("mcp-job", &*job);
            }
        });
        Ok(job)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn cancelling_a_finished_scan_spares_the_waiting_preview_batch() {
        let jobs = Arc::new(Jobs::default());
        let batch = Arc::new(tokio::sync::Mutex::new(()));
        let guard = batch.clone().lock_owned().await;
        let scan = jobs
            .start_with_batch("scan", None, Some(guard), |_, _| Ok(Value::Null))
            .unwrap();

        let _preview = tokio::time::timeout(Duration::from_secs(5), batch.lock())
            .await
            .unwrap();
        let batch_cancel = AtomicBool::new(false);
        let job = jobs.cancel(&scan.id, &batch_cancel).unwrap();
        assert!(!batch_cancel.load(Ordering::SeqCst));
        assert_eq!(job.status, "completed");
    }

    #[tokio::test]
    async fn shutdown_after_a_scan_error_spares_the_waiting_preview_batch() {
        let jobs = Arc::new(Jobs::default());
        let batch = Arc::new(tokio::sync::Mutex::new(()));
        let guard = batch.clone().lock_owned().await;
        let scan = jobs
            .start_with_batch("scan", None, Some(guard), |_, _| bail!("scan failed"))
            .unwrap();

        let _preview = tokio::time::timeout(Duration::from_secs(5), batch.lock())
            .await
            .unwrap();
        let batch_cancel = AtomicBool::new(false);
        jobs.cancel_all(Some(&batch_cancel));
        assert!(!batch_cancel.load(Ordering::SeqCst));
        assert_eq!(jobs.get(&scan.id).unwrap().status, "failed");
    }
}
