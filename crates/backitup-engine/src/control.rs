use crate::EngineError;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};

/// Cooperative pause/resume/cancel control shared with a running job.
#[derive(Debug, Default)]
pub struct JobControl {
    paused: AtomicBool,
    cancelled: Arc<AtomicBool>,
    gate: Mutex<()>,
    wake: Condvar,
}

impl JobControl {
    pub fn new() -> Self {
        Self::default()
    }

    /// The cancel switch itself, for later steps of the same job.
    pub fn cancel_switch(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.cancelled)
    }

    pub fn pause(&self) {
        self.paused.store(true, Ordering::SeqCst);
        // Wake a waiter so it can observe that it is now paused.
        self.wake.notify_all();
    }

    pub fn resume(&self) {
        self.paused.store(false, Ordering::SeqCst);
        self.wake.notify_all();
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        // Unblock a paused job so it can observe cancellation.
        self.wake.notify_all();
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::SeqCst)
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    /// Check cancellation, then block while paused. Called between chunks.
    pub fn checkpoint(&self) -> Result<(), EngineError> {
        if self.cancelled.load(Ordering::SeqCst) {
            return Err(EngineError::Cancelled);
        }
        if self.paused.load(Ordering::SeqCst) {
            let mut guard = self.gate.lock().unwrap_or_else(|e| e.into_inner());
            while self.paused.load(Ordering::SeqCst) && !self.cancelled.load(Ordering::SeqCst) {
                guard = self.wake.wait(guard).unwrap_or_else(|e| e.into_inner());
            }
        }
        if self.cancelled.load(Ordering::SeqCst) {
            return Err(EngineError::Cancelled);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn cancel_wins_even_while_paused() {
        let control = Arc::new(JobControl::new());
        control.pause();
        let waiter = {
            let control = Arc::clone(&control);
            std::thread::spawn(move || control.checkpoint())
        };
        std::thread::sleep(Duration::from_millis(30));
        control.cancel();
        assert!(matches!(
            waiter.join().unwrap(),
            Err(EngineError::Cancelled)
        ));
    }
}
