//! Correlated UI requests. Expired requests cannot later perform a catalog write.
use anyhow::{Result, ensure};
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tauri::Emitter;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

#[derive(Clone, Serialize)]
pub struct UiRequest {
    pub id: String,
    pub name: String,
    pub arguments: Value,
    pub remaining_ms: u64,
}
struct Pending {
    request: UiRequest,
    deadline: Instant,
    claimed: bool,
    executing: bool,
    operation_error: Option<anyhow::Error>,
    stop: CancellationToken,
    client: CancellationToken,
    reply: oneshot::Sender<Result<Value>>,
}
#[derive(Default)]
pub struct Bridge {
    pending: Mutex<HashMap<String, Pending>>,
    next: AtomicU64,
    pub serial: tokio::sync::Mutex<()>,
}
impl Bridge {
    pub async fn request(
        self: &Arc<Self>,
        app: Option<&tauri::AppHandle>,
        name: String,
        arguments: Value,
        stop: CancellationToken,
        client: CancellationToken,
    ) -> Result<Value> {
        let _serial = tokio::select! {
            guard = self.serial.lock() => guard,
            _ = client.cancelled() => anyhow::bail!("MCP request cancelled"),
        };
        ensure!(!stop.is_cancelled(), "MCP server is stopped");
        let timeout = Duration::from_secs(match name.as_str() {
            "request_photo_removal" | "request_catalog_switch" | "request_update" | "preferences_action" => 120,
            _ => 30,
        });
        let id = format!("ui-{}", self.next.fetch_add(1, Ordering::SeqCst) + 1);
        let request = UiRequest {
            id: id.clone(),
            name,
            arguments,
            remaining_ms: timeout.as_millis() as u64,
        };
        let (reply, mut receiver) = oneshot::channel();
        self.pending.lock().unwrap().insert(
            id.clone(),
            Pending {
                request: request.clone(),
                deadline: Instant::now() + timeout,
                claimed: false,
                executing: false,
                operation_error: None,
                stop,
                client: client.clone(),
                reply,
            },
        );
        let _cleanup = PendingGuard {
            bridge: self.clone(),
            id: id.clone(),
            app: app.cloned(),
        };
        if let Some(app) = app
            && let Err(error) = app.emit("mcp-request", &request)
        {
            self.pending.lock().unwrap().remove(&id);
            return Err(error.into());
        }
        let result = tokio::select! {
            result = &mut receiver => Some(result),
            _ = tokio::time::sleep(timeout) => None,
            _ = client.cancelled() => None,
        };
        let result = match result {
            Some(reply) => reply,
            None => {
                {
                    let mut pending = self.pending.lock().unwrap();
                    if pending.get(&id).is_some_and(|request| !request.executing) {
                        pending.remove(&id);
                        anyhow::bail!("UI request expired or cancelled; no MCP change was executed");
                    }
                }
                tokio::time::timeout(Duration::from_secs(120), receiver).await
                    .context("UI response lost after execution started; inspect the catalog before retrying")?
            }
        };
        self.pending.lock().unwrap().remove(&id);
        result.context("UI disconnected; check current state before retrying")?
    }
    pub fn claim(&self, id: &str) -> Result<UiRequest> {
        let mut pending = self.pending.lock().unwrap();
        let request = pending
            .get_mut(id)
            .ok_or_else(|| anyhow::anyhow!("UI request expired"))?;
        ensure!(
            !request.claimed && !request.client.is_cancelled() && Instant::now() < request.deadline,
            "UI request expired or already claimed"
        );
        request.claimed = true;
        let mut claimed = request.request.clone();
        claimed.remaining_ms = request.deadline.saturating_duration_since(Instant::now()).as_millis() as u64;
        Ok(claimed)
    }
    pub fn begin(&self, id: &str) -> Result<UiRequest> {
        let mut pending = self.pending.lock().unwrap();
        let request = pending
            .get_mut(id)
            .ok_or_else(|| anyhow::anyhow!("UI request expired"))?;
        ensure!(
            request.claimed
                && !request.executing
                && !request.stop.is_cancelled()
                && !request.client.is_cancelled()
                && Instant::now() < request.deadline,
            "UI request expired or already executed"
        );
        request.executing = true;
        Ok(request.request.clone())
    }
    /// Keep the typed backend failure while the UI acknowledges and releases its editing lock.
    pub fn operation_failed(&self, id: &str, error: anyhow::Error) -> String {
        let message = format!("{error:#}");
        if let Some(pending) = self.pending.lock().unwrap().get_mut(id) {
            pending.operation_error = Some(error);
        }
        message
    }
    pub fn complete(&self, id: &str, value: Value, error: Option<String>) -> Result<()> {
        let pending = self
            .pending
            .lock()
            .unwrap()
            .remove(id)
            .ok_or_else(|| anyhow::anyhow!("UI request expired"))?;
        let error = pending.operation_error.or_else(|| error.map(anyhow::Error::msg));
        pending.reply.send(match error {
            Some(error) => Err(error),
            None => Ok(value),
        }).map_err(|_| anyhow::anyhow!("MCP client disconnected before acknowledgement"))
    }
    #[cfg(test)]
    pub fn queued(&self) -> Vec<UiRequest> {
        self.pending
            .lock()
            .unwrap()
            .values()
            .filter(|request| !request.claimed)
            .map(|request| request.request.clone())
            .collect()
    }
    pub fn stop(&self) {
        let mut requests = self.pending.lock().unwrap();
        // In-flight writes must finish and report their actual result.
        let queued: Vec<_> = requests
            .iter()
            .filter(|(_, request)| !request.executing)
            .map(|(id, _)| id.clone())
            .collect();
        for id in queued {
            if let Some(request) = requests.remove(&id) {
                let _ = request.reply.send(Err(anyhow::anyhow!("MCP server stopped")));
            }
        }
    }
}
use anyhow::Context;

struct PendingGuard {
    bridge: Arc<Bridge>,
    id: String,
    app: Option<tauri::AppHandle>,
}
impl Drop for PendingGuard {
    fn drop(&mut self) {
        self.bridge.pending.lock().unwrap().remove(&self.id);
        if let Some(app) = &self.app {
            let _ = app.emit("mcp-request-closed", &self.id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deadline_is_checked_before_claim_and_again_before_execution() {
        let bridge = Bridge::default();
        let (reply, _receiver) = oneshot::channel();
        bridge.pending.lock().unwrap().insert(
            "expired".into(),
            Pending {
                request: UiRequest {
                    id: "expired".into(),
                    name: "set_view".into(),
                    arguments: Value::Null,
                    remaining_ms: 0,
                },
                deadline: Instant::now(),
                claimed: false,
                executing: false,
                operation_error: None,
                stop: CancellationToken::new(),
                client: CancellationToken::new(),
                reply,
            },
        );
        assert!(bridge.claim("expired").is_err());
        bridge
            .pending
            .lock()
            .unwrap()
            .get_mut("expired")
            .unwrap()
            .claimed = true;
        assert!(bridge.begin("expired").is_err());
    }
}
