use parking_lot::Mutex;
use std::time::{Duration, Instant};

/// Tracks voice model residency and enforces automatic idle eviction from RAM/VRAM
/// so the daemon returns to < 30 MB RSS when no one is speaking.
pub struct ModelLifecycle {
    idle_evict: Duration,
    state: Mutex<LifecycleState>,
}

struct LifecycleState {
    loaded: bool,
    model_name: Option<String>,
    last_used: Instant,
    evictions: u64,
}

impl ModelLifecycle {
    pub fn new(idle_evict_secs: u64) -> Self {
        Self {
            idle_evict: Duration::from_secs(idle_evict_secs.max(15)),
            state: Mutex::new(LifecycleState {
                loaded: false,
                model_name: None,
                last_used: Instant::now(),
                evictions: 0,
            }),
        }
    }

    pub fn mark_loaded(&self, model_name: impl Into<String>) {
        let mut st = self.state.lock();
        st.loaded = true;
        st.model_name = Some(model_name.into());
        st.last_used = Instant::now();
    }

    pub fn touch(&self) {
        let mut st = self.state.lock();
        st.last_used = Instant::now();
    }

    pub fn is_loaded(&self) -> bool {
        self.state.lock().loaded
    }

    /// Checks whether models have been idle past the TTL and returns `true` if evicted.
    pub fn evict_if_idle(&self) -> bool {
        let mut st = self.state.lock();
        if st.loaded && st.last_used.elapsed() >= self.idle_evict {
            st.loaded = false;
            st.model_name = None;
            st.evictions += 1;
            return true;
        }
        false
    }

    pub fn force_evict(&self) {
        let mut st = self.state.lock();
        if st.loaded {
            st.loaded = false;
            st.model_name = None;
            st.evictions += 1;
        }
    }
}
