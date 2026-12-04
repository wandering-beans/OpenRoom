//! Bounded decoder admission. Interactive requests overtake queued background work.
use anyhow::{Result, ensure};
use std::{
    collections::{HashSet, VecDeque},
    sync::{Condvar, Mutex},
    time::Duration,
};

#[derive(Default)]
struct Pending {
    ticket: u64,
    waiting: VecDeque<(u64, i64, u8)>,
    active: HashSet<i64>,
    encoding: Option<i64>,
    completed: bool,
}
pub struct Queue {
    capacity: usize,
    initial_capacity: usize,
    pending: Mutex<Pending>,
    changed: Condvar,
}
pub struct Job<'a> {
    queue: &'a Queue,
    id: i64,
}
#[cfg(any(windows, test))]
fn memory_capacity(total: u64, available: u64) -> usize {
    const GIB: u64 = 1024 * 1024 * 1024;
    // One large RAW decoder can retain around a GiB before encoding and editor buffers.
    if available < 4 * GIB { 1 }
    else if total >= 30 * GIB && available >= 8 * GIB { 4 }
    else { 2 }
}

#[cfg(windows)]
fn current_memory_capacity() -> usize {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut memory = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    if unsafe { GlobalMemoryStatusEx(&mut memory) }.is_err() { return 1; }
    memory_capacity(memory.ullTotalPhys, memory.ullAvailPhys)
}

#[cfg(windows)]
fn default_capacity() -> usize {
    let cpu_limit = if std::thread::available_parallelism().map_or(1, usize::from) >= 16 { 4 } else { 2 };
    cpu_limit.min(current_memory_capacity())
}

#[cfg(windows)]
pub(crate) fn raw_cache_headroom() -> bool { current_memory_capacity() == 4 }

#[cfg(not(target_os = "windows"))]
pub(crate) fn raw_cache_headroom() -> bool { false }

#[cfg(not(target_os = "windows"))]
fn default_capacity() -> usize {
    2
}

impl Default for Queue {
    fn default() -> Self {
        match std::env::var("AE_BENCH_IMPORT_WORKERS").as_deref() {
            Ok("2") => Self::new(2, 2),
            Ok("4") => Self::new(4, 4),
            _ => Self::new(default_capacity(), 2),
        }
    }
}

impl Queue {
    fn new(capacity: usize, initial_capacity: usize) -> Self {
        Self {
            capacity,
            initial_capacity: initial_capacity.min(capacity),
            pending: Mutex::default(),
            changed: Condvar::new(),
        }
    }
    pub(crate) fn capacity(&self) -> usize {
        #[cfg(windows)]
        { self.capacity.min(current_memory_capacity()) }
        #[cfg(not(windows))]
        { self.capacity }
    }
    pub fn enter(
        &self,
        id: i64,
        priority: u8,
        cancelled: &dyn Fn() -> bool,
        foreground_busy: &dyn Fn() -> bool,
    ) -> Result<Job<'_>> {
        let mut pending = self.pending.lock().unwrap();
        let ticket = pending.ticket;
        pending.ticket += 1;
        pending.waiting.push_back((ticket, id, priority));
        loop {
            if cancelled() {
                pending.waiting.retain(|job| job.0 != ticket);
                self.changed.notify_all();
                anyhow::bail!("プレビュー生成を中止しました。");
            }
            let next = pending
                .waiting
                .iter()
                .filter(|job| !pending.active.contains(&job.1))
                .max_by_key(|job| (job.2, std::cmp::Reverse(job.0)))
                .map(|job| job.0);
            let limit = if pending.completed {
                self.capacity
            } else {
                self.initial_capacity
            };
            if pending.active.len() < limit + usize::from(self.capacity > 2 && pending.encoding.is_some())
                && next == Some(ticket)
                && (priority == 2 || !foreground_busy())
            {
                pending.waiting.retain(|job| job.0 != ticket);
                ensure!(pending.active.insert(id));
                return Ok(Job { queue: self, id });
            }
            pending = self
                .changed
                .wait_timeout(pending, Duration::from_millis(10))
                .unwrap()
                .0;
        }
    }
}
impl Job<'_> {
    pub(crate) fn pixels_ready(&self) {
        let mut pending = self.queue.pending.lock().unwrap();
        if pending.encoding.is_none() {
            pending.encoding = Some(self.id);
            self.queue.changed.notify_all();
        }
    }
}
impl Drop for Job<'_> {
    fn drop(&mut self) {
        let mut pending = self.queue.pending.lock().unwrap();
        pending.active.remove(&self.id);
        if pending.encoding == Some(self.id) { pending.encoding = None; }
        pending.completed = true;
        drop(pending);
        self.queue.changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    };
    #[test]
    fn memory_budget_reduces_simultaneous_decoders() {
        let gib = 1024u64.pow(3);
        assert_eq!(memory_capacity(32 * gib, 3 * gib), 1);
        assert_eq!(memory_capacity(16 * gib, 7 * gib), 2);
        assert_eq!(memory_capacity(32 * gib, 8 * gib), 4);
        assert_eq!(Queue::new(1, 2).initial_capacity, 1);
    }
    #[test]
    fn encoding_allows_another_photo_but_keeps_its_own_slot_exclusive() {
        let queue = Queue::new(4, 2);
        let first = queue.enter(1, 0, &|| false, &|| false).unwrap();
        let _second = queue.enter(2, 0, &|| false, &|| false).unwrap();
        first.pixels_ready();
        let third = queue.enter(3, 0, &|| false, &|| false).unwrap();
        drop(third);
        std::thread::scope(|scope| {
            let (tx, rx) = mpsc::channel();
            let queue = &queue;
            scope.spawn(move || {
                let _next = queue.enter(1, 2, &|| false, &|| false).unwrap();
                tx.send(()).unwrap();
            });
            assert!(rx.recv_timeout(Duration::from_millis(50)).is_err());
            drop(first);
            rx.recv_timeout(Duration::from_secs(3)).unwrap();
        });
    }
    #[test]
    fn larger_queue_starts_small_until_the_first_job_finishes() {
        let queue = Queue::new(4, 2);
        let first = queue.enter(1, 0, &|| false, &|| false).unwrap();
        let _second = queue.enter(2, 0, &|| false, &|| false).unwrap();
        std::thread::scope(|scope| {
            let (tx, rx) = mpsc::channel();
            let queue_ref = &queue;
            scope.spawn(move || {
                let job = queue_ref.enter(3, 0, &|| false, &|| false).unwrap();
                tx.send(job).unwrap();
            });
            assert!(rx.recv_timeout(Duration::from_millis(50)).is_err());
            drop(first);
            let _third = rx.recv_timeout(Duration::from_secs(2)).unwrap();
            let _fourth = queue.enter(4, 0, &|| false, &|| false).unwrap();
            let _fifth = queue.enter(5, 0, &|| false, &|| false).unwrap();
        });
    }

    #[test]
    fn selected_photo_overtakes_background_and_duplicate_waits() {
        let queue = Arc::new(Queue::new(2, 2));
        let a = queue.enter(1, 0, &|| false, &|| false).unwrap();
        let b = queue.enter(2, 0, &|| false, &|| false).unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::scope(|scope| {
            let mut releases = Vec::new();
            for (id, priority) in [(3, 0), (4, 1), (5, 2), (1, 2)] {
                let queue = queue.clone();
                let tx = tx.clone();
                let (release, wait) = mpsc::channel();
                releases.push(release);
                scope.spawn(move || {
                    let _job = queue.enter(id, priority, &|| false, &|| false).unwrap();
                    tx.send(id).unwrap();
                    wait.recv().unwrap();
                });
            }
            let deadline = std::time::Instant::now() + Duration::from_secs(3);
            while queue.pending.lock().unwrap().waiting.len() != 4 {
                assert!(std::time::Instant::now() < deadline);
                std::thread::yield_now();
            }
            drop(b);
            assert_eq!(rx.recv_timeout(Duration::from_secs(3)).unwrap(), 5);
            assert_eq!(queue.pending.lock().unwrap().active.len(), 2);
            releases[2].send(()).unwrap();
            assert_eq!(rx.recv_timeout(Duration::from_secs(3)).unwrap(), 4);
            releases[1].send(()).unwrap();
            assert_eq!(rx.recv_timeout(Duration::from_secs(3)).unwrap(), 3);
            releases[0].send(()).unwrap();
            drop(a);
            assert_eq!(rx.recv_timeout(Duration::from_secs(3)).unwrap(), 1);
            releases[3].send(()).unwrap();
        });
        assert!(queue.pending.lock().unwrap().active.is_empty());
        let cancelled = AtomicBool::new(true);
        assert!(
            queue
                .enter(9, 2, &|| cancelled.load(Ordering::Relaxed), &|| false)
                .is_err()
        );
        assert!(queue.pending.lock().unwrap().waiting.is_empty());
    }
}
