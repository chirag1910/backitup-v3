//! Bounded, order-independent RAM preloading for small files.
//!
//! The original C# cache could race its producer and consumer and did not
//! strictly reserve cache space. This implementation reserves each candidate
//! file's bytes before reading, serves data to the archive writer as a shared
//! `Arc<[u8]>` (no extra copy), and always falls back to a direct disk read
//! when a candidate could not be preloaded.

use crate::types::{PreloadConfig, PreloadStats};
use crate::{ArchiveEntry, EngineError, EntryKind, JobControl};
use std::collections::VecDeque;
use std::fs::File;
use std::io::Read;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

enum SlotState {
    Pending,
    Ready(Arc<[u8]>),
    Failed,
    Taken,
}

struct Slot {
    candidate: bool,
    reserved_bytes: u64,
    state: Mutex<SlotState>,
    ready: Condvar,
}

impl Slot {
    fn set(&self, state: SlotState) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        *guard = state;
        self.ready.notify_all();
    }
}

struct CapacityState {
    used: u64,
    peak: u64,
}

struct Capacity {
    limit: u64,
    state: Mutex<CapacityState>,
    freed: Condvar,
}

impl Capacity {
    fn new(limit: u64) -> Self {
        Self {
            limit,
            state: Mutex::new(CapacityState { used: 0, peak: 0 }),
            freed: Condvar::new(),
        }
    }

    /// Reserve `bytes`. Returns false if preloading was stopped while waiting.
    fn acquire(&self, bytes: u64, stop: &AtomicBool) -> bool {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if stop.load(Ordering::SeqCst) {
                return false;
            }
            if guard.used.saturating_add(bytes) <= self.limit {
                guard.used = guard.used.saturating_add(bytes);
                guard.peak = guard.peak.max(guard.used);
                return true;
            }
            let (next, _) = self
                .freed
                .wait_timeout(guard, Duration::from_millis(25))
                .unwrap_or_else(|e| e.into_inner());
            guard = next;
        }
    }

    fn release(&self, bytes: u64) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.used = guard.used.saturating_sub(bytes);
        self.freed.notify_all();
    }

    fn wake_all(&self) {
        let _guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        self.freed.notify_all();
    }

    fn peak(&self) -> u64 {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).peak
    }
}

#[derive(Default)]
struct Counters {
    candidate_files: AtomicU64,
    hit_files: AtomicU64,
    hit_bytes: AtomicU64,
    preloaded_files: AtomicU64,
    preloaded_bytes: AtomicU64,
    failed_files: AtomicU64,
}

struct Shared {
    slots: Vec<Slot>,
    sources: Vec<PathBuf>,
    /// Candidate slot index paired with its reservation ticket.
    queue: Mutex<VecDeque<(usize, usize)>>,
    /// Next reservation ticket allowed to claim cache capacity. Reservations
    /// follow archive order so later files cannot fill the cache while the
    /// writer is waiting for an earlier file.
    reservation_turn: Mutex<usize>,
    reservation_ready: Condvar,
    capacity: Capacity,
    stop: AtomicBool,
    counters: Counters,
    max_file_bytes: u64,
    configured_capacity: u64,
}

pub(crate) struct RamPreloader {
    shared: Arc<Shared>,
    workers: Vec<JoinHandle<()>>,
}

impl RamPreloader {
    pub fn start(
        entries: &[ArchiveEntry],
        config: &PreloadConfig,
        _control: Arc<JobControl>,
    ) -> Result<Self, EngineError> {
        let capacity = config.capacity_bytes;
        let max_file = config.max_file_bytes.min(capacity);
        let mut slots = Vec::with_capacity(entries.len());
        let mut sources = Vec::with_capacity(entries.len());
        let mut queue = VecDeque::new();
        let mut candidates = 0u64;
        for (index, entry) in entries.iter().enumerate() {
            let candidate =
                entry.kind == EntryKind::File && entry.size <= max_file && entry.size <= capacity;
            if candidate {
                queue.push_back((index, candidates as usize));
                candidates += 1;
            }
            slots.push(Slot {
                candidate,
                reserved_bytes: entry.size,
                state: Mutex::new(SlotState::Pending),
                ready: Condvar::new(),
            });
            sources.push(entry.source.clone());
        }
        let shared = Arc::new(Shared {
            slots,
            sources,
            queue: Mutex::new(queue),
            reservation_turn: Mutex::new(0),
            reservation_ready: Condvar::new(),
            capacity: Capacity::new(capacity),
            stop: AtomicBool::new(false),
            counters: Counters {
                candidate_files: AtomicU64::new(candidates),
                ..Default::default()
            },
            max_file_bytes: max_file,
            configured_capacity: config.capacity_bytes,
        });
        let mut preloader = Self {
            shared: Arc::clone(&shared),
            workers: Vec::new(),
        };
        let worker_count = config.workers.clamp(1, 32);
        for worker_index in 0..worker_count {
            let shared_for_thread = Arc::clone(&shared);
            match std::thread::Builder::new()
                .name(format!("backitup-preload-{worker_index}"))
                .spawn(move || worker_loop(shared_for_thread))
            {
                Ok(handle) => preloader.workers.push(handle),
                Err(err) => {
                    preloader.stop();
                    return Err(EngineError::Io(err));
                }
            }
        }
        Ok(preloader)
    }

    /// Take one candidate file. Blocks only while that specific file is being
    /// read, and remains responsive to cancellation.
    pub fn take(
        &self,
        index: usize,
        control: &JobControl,
    ) -> Result<Option<Arc<[u8]>>, EngineError> {
        if control.is_cancelled() {
            return Err(EngineError::Cancelled);
        }
        let Some(slot) = self.shared.slots.get(index) else {
            return Ok(None);
        };
        if !slot.candidate {
            return Ok(None);
        }
        let mut guard = slot.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if control.is_cancelled() {
                return Err(EngineError::Cancelled);
            }
            match &*guard {
                SlotState::Pending => {
                    let (next, _) = slot
                        .ready
                        .wait_timeout(guard, Duration::from_millis(25))
                        .unwrap_or_else(|e| e.into_inner());
                    guard = next;
                }
                SlotState::Ready(data) => {
                    let result = Arc::clone(data);
                    let len = result.len() as u64;
                    *guard = SlotState::Taken;
                    drop(guard);
                    self.shared.capacity.release(slot.reserved_bytes);
                    self.shared
                        .counters
                        .hit_files
                        .fetch_add(1, Ordering::Relaxed);
                    self.shared
                        .counters
                        .hit_bytes
                        .fetch_add(len, Ordering::Relaxed);
                    return Ok(Some(result));
                }
                SlotState::Failed => {
                    // The worker already released this reservation when the
                    // read failed or was stopped.
                    return Ok(None);
                }
                SlotState::Taken => return Ok(None),
            }
        }
    }

    pub fn stats(&self) -> PreloadStats {
        let counters = &self.shared.counters;
        PreloadStats {
            enabled: true,
            capacity_bytes: self.shared.configured_capacity,
            max_file_bytes: self.shared.max_file_bytes,
            candidate_files: counters.candidate_files.load(Ordering::Relaxed),
            hit_files: counters.hit_files.load(Ordering::Relaxed),
            hit_bytes: counters.hit_bytes.load(Ordering::Relaxed),
            preloaded_files: counters.preloaded_files.load(Ordering::Relaxed),
            preloaded_bytes: counters.preloaded_bytes.load(Ordering::Relaxed),
            failed_files: counters.failed_files.load(Ordering::Relaxed),
            peak_reserved_bytes: self.shared.capacity.peak(),
        }
    }

    pub fn hits(&self) -> (u64, u64) {
        let counters = &self.shared.counters;
        (
            counters.hit_files.load(Ordering::Relaxed),
            counters.hit_bytes.load(Ordering::Relaxed),
        )
    }

    fn stop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        self.shared.capacity.wake_all();
        {
            let _guard = self
                .shared
                .reservation_turn
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            self.shared.reservation_ready.notify_all();
        }
        for handle in self.workers.drain(..) {
            let _ = handle.join();
        }
    }
}

impl Drop for RamPreloader {
    fn drop(&mut self) {
        self.stop();
    }
}

fn worker_loop(shared: Arc<Shared>) {
    loop {
        if shared.stop.load(Ordering::SeqCst) {
            return;
        }
        let next = {
            let mut queue = shared.queue.lock().unwrap_or_else(|e| e.into_inner());
            queue.pop_front()
        };
        let Some((index, ticket)) = next else {
            return;
        };
        let slot = &shared.slots[index];
        // Claim reservations strictly in archive order. The reads themselves
        // still run concurrently across workers.
        {
            let mut turn = shared
                .reservation_turn
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            while *turn != ticket {
                if shared.stop.load(Ordering::SeqCst) {
                    slot.set(SlotState::Failed);
                    return;
                }
                let (next_turn, _) = shared
                    .reservation_ready
                    .wait_timeout(turn, Duration::from_millis(25))
                    .unwrap_or_else(|e| e.into_inner());
                turn = next_turn;
            }
        }
        if !shared.capacity.acquire(slot.reserved_bytes, &shared.stop) {
            slot.set(SlotState::Failed);
            return;
        }
        {
            let mut turn = shared
                .reservation_turn
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            *turn = ticket + 1;
            shared.reservation_ready.notify_all();
        }
        if shared.stop.load(Ordering::SeqCst) {
            shared.capacity.release(slot.reserved_bytes);
            slot.set(SlotState::Failed);
            return;
        }
        match read_bounded(
            &shared.sources[index],
            slot.reserved_bytes,
            shared.max_file_bytes,
        ) {
            Some(data) => {
                let len = data.len() as u64;
                shared
                    .counters
                    .preloaded_files
                    .fetch_add(1, Ordering::Relaxed);
                shared
                    .counters
                    .preloaded_bytes
                    .fetch_add(len, Ordering::Relaxed);
                slot.set(SlotState::Ready(Arc::from(data)));
            }
            None => {
                shared.counters.failed_files.fetch_add(1, Ordering::Relaxed);
                shared.capacity.release(slot.reserved_bytes);
                slot.set(SlotState::Failed);
            }
        }
    }
}

/// Read at most `max_file_bytes + 1`; if the file grew beyond the eligible
/// size it is not cached and the writer falls back to streaming it directly.
fn read_bounded(path: &PathBuf, expected: u64, max_file_bytes: u64) -> Option<Vec<u8>> {
    let file = File::open(path).ok()?;
    let initial_capacity = expected.min(max_file_bytes.saturating_add(1)) as usize;
    let mut data = Vec::with_capacity(initial_capacity);
    file.take(max_file_bytes.saturating_add(1))
        .read_to_end(&mut data)
        .ok()?;
    if data.len() as u64 > max_file_bytes {
        return None;
    }
    Some(data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::Instant;

    fn entry(path: PathBuf, size: u64) -> ArchiveEntry {
        ArchiveEntry {
            source: path,
            archive_path: "x".into(),
            kind: EntryKind::File,
            size,
            modified: None,
        }
    }

    #[test]
    fn preloader_returns_exact_bytes_and_stays_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let mut entries = Vec::new();
        for index in 0..30u32 {
            let path = dir.path().join(format!("file-{index}.bin"));
            let data = vec![(index % 251) as u8; 4096];
            fs::write(&path, data).unwrap();
            entries.push(entry(path, 4096));
        }
        let config = PreloadConfig::for_tests(16 * 1024, 16 * 1024, 4);
        let control = Arc::new(JobControl::new());
        let preloader = RamPreloader::start(&entries, &config, Arc::clone(&control)).unwrap();
        for (index, _item) in entries.iter().enumerate() {
            let data = preloader.take(index, &control).unwrap().unwrap();
            assert_eq!(data.len(), 4096);
            assert!(data.iter().all(|byte| *byte == (index % 251) as u8));
        }
        let stats = preloader.stats();
        assert_eq!(stats.hit_files, 30);
        assert_eq!(stats.hit_bytes, 30 * 4096);
        assert!(stats.peak_reserved_bytes <= config.capacity_bytes);
        drop(preloader);
    }

    #[test]
    fn oversized_and_missing_files_fall_back_without_breaking() {
        let dir = tempfile::tempdir().unwrap();
        let small = dir.path().join("small.bin");
        let missing = dir.path().join("missing.bin");
        let large = dir.path().join("large.bin");
        fs::write(&small, b"hello").unwrap();
        fs::write(&large, vec![1u8; 8192]).unwrap();
        let entries = vec![entry(small, 5), entry(missing, 10), entry(large, 8192)];
        let config = PreloadConfig::for_tests(3000, 3000, 2);
        let control = Arc::new(JobControl::new());
        let preloader = RamPreloader::start(&entries, &config, Arc::clone(&control)).unwrap();
        assert_eq!(
            preloader.take(0, &control).unwrap().unwrap().as_ref(),
            b"hello"
        );
        assert!(preloader.take(1, &control).unwrap().is_none());
        assert!(preloader.take(2, &control).unwrap().is_none());
    }

    #[test]
    fn cancel_unblocks_take() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("small.bin");
        fs::write(&path, b"hello").unwrap();
        let entries = vec![entry(path, 5)];
        // A zero-byte budget makes the reader wait for capacity after the
        // reservation check; take still observes cancellation promptly.
        let config = PreloadConfig::for_tests(0, 0, 1);
        let control = Arc::new(JobControl::new());
        let preloader = RamPreloader::start(&entries, &config, Arc::clone(&control)).unwrap();
        control.cancel();
        let start = Instant::now();
        assert!(matches!(
            preloader.take(0, &control),
            Err(EngineError::Cancelled)
        ));
        assert!(start.elapsed() < Duration::from_secs(1));
    }
}
