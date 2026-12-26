use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Phase {
    #[default]
    Starting,
    Downloading,
    Verifying,
    Extracting,
    /// Moving an unfinished download from memory to the drive.
    Saving,
    /// Making the disk bigger.
    Resizing,
    Writing,
}

/// Written by the worker, read by the menu.
#[derive(Default)]
pub struct Progress {
    step: Mutex<(Phase, String)>,
    done: AtomicU64,
    total: AtomicU64,
    cancel: AtomicBool,
    discard: AtomicBool,
}

impl Progress {
    pub fn start(&self, phase: Phase, label: &str, done: u64, total: u64) {
        let mut step = self.step.lock().unwrap();
        self.done.store(done, Relaxed);
        self.total.store(total, Relaxed);
        *step = (phase, label.to_string());
    }
    pub fn add(&self, n: u64) {
        self.done.fetch_add(n, Relaxed);
    }
    pub fn snapshot(&self) -> (Phase, String, u64, u64) {
        let step = self.step.lock().unwrap();
        (step.0, step.1.clone(), self.done.load(Relaxed), self.total.load(Relaxed))
    }
    /// The first call stops the work; a second also gives up on keeping the partial download.
    pub fn cancel(&self) {
        if self.cancel.swap(true, Relaxed) {
            self.discard.store(true, Relaxed);
        }
    }
    pub fn discarded(&self) -> bool {
        self.discard.load(Relaxed)
    }
    pub fn cancelled(&self) -> bool {
        self.cancel.load(Relaxed)
    }
    pub fn check(&self) -> anyhow::Result<()> {
        if self.cancelled() {
            return Err(crate::Cancelled.into());
        }
        Ok(())
    }
}

/// Speed over the last few seconds, so it reacts without jumping around.
#[derive(Default)]
pub struct RateMeter {
    step: Option<(Phase, String)>,
    samples: VecDeque<(Instant, u64)>,
}

impl RateMeter {
    const WINDOW: Duration = Duration::from_secs(5);

    pub fn update(&mut self, now: Instant, phase: Phase, label: &str, done: u64) {
        let same = self.step.as_ref().is_some_and(|(p, l)| *p == phase && l == label);
        let backwards = self.samples.back().is_some_and(|s| s.1 > done);
        if !same || backwards {
            self.step = Some((phase, label.to_string()));
            self.samples.clear();
        }
        self.samples.push_back((now, done));
        while self.samples.len() > 2 && now - self.samples[0].0 > Self::WINDOW {
            self.samples.pop_front();
        }
    }

    /// Bytes per second.
    pub fn rate(&self) -> Option<f64> {
        let (a, b) = (self.samples.front()?, self.samples.back()?);
        let secs = (b.0 - a.0).as_secs_f64();
        (secs >= 0.5).then(|| (b.1 - a.1) as f64 / secs)
    }
}

pub fn human(bytes: u64) -> String {
    let b = bytes as f64;
    match bytes {
        0..=999 => format!("{bytes} B"),
        1_000..=999_999 => format!("{:.0} KB", b / 1e3),
        1_000_000..=999_999_999 => format!("{:.1} MB", b / 1e6),
        _ => format!("{:.2} GB", b / 1e9),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rate_uses_recent_window_and_resets_per_step() {
        let t = Instant::now();
        let mut m = RateMeter::default();
        for i in 0..20u64 {
            m.update(t + Duration::from_secs(i), Phase::Downloading, "a", i * 100);
        }
        assert_eq!(m.rate().unwrap().round(), 100.0);
        m.update(t + Duration::from_secs(21), Phase::Extracting, "a", 0);
        assert!(m.rate().is_none());
    }
}
