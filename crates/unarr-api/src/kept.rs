//! Answers kept ready (`routes::radarr::movie_index`, `collection_index`)
//! let go when nobody asked for them for a while: the 8 MB of the movie
//! index at 2,000 movies are worth keeping while the page is used, not
//! for the hours the process then sits idle on a NAS. The next request
//! builds the answer again from the database, as the first one did.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::time::Instant;

/// How long a kept answer may go unasked before it is let go: the time
/// the title parsers' compiled patterns are kept (`PATTERN_IDLE`).
pub const KEPT_IDLE: Duration = unarr_core::fs::PATTERN_IDLE;

/// How often an idle answer is looked at.
const SWEEP: Duration = Duration::from_secs(30);

/// A kept answer, `None` until built and once let go.
pub struct Kept<T> {
    pub ready: Arc<tokio::sync::Mutex<Option<T>>>,
    used: Arc<Mutex<Instant>>,
    sweeping: Arc<AtomicBool>,
}

impl<T: Send + 'static> Kept<T> {
    pub fn new() -> Kept<T> {
        Kept {
            ready: Arc::new(tokio::sync::Mutex::new(None)),
            used: Arc::new(Mutex::new(Instant::now())),
            sweeping: Arc::new(AtomicBool::new(false)),
        }
    }

    /// An answer is asked for: it is kept [`KEPT_IDLE`] from now, and a
    /// task lets it go after that, if nothing asked again meanwhile.
    pub fn used(&self) {
        *self.used.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
        if self.sweeping.swap(true, Ordering::SeqCst) {
            return;
        }
        let (ready, used, sweeping) = (self.ready.clone(), self.used.clone(), self.sweeping.clone());
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(SWEEP).await;
                let idle = used.lock().unwrap_or_else(|e| e.into_inner()).elapsed() >= KEPT_IDLE;
                // An answer being built holds the lock: it is in use.
                let Some(mut kept) = idle.then(|| ready.try_lock().ok()).flatten() else {
                    continue;
                };
                *kept = None;
                drop(kept);
                unarr_core::fs::release_memory();
                sweeping.store(false, Ordering::SeqCst);
                // A request meanwhile found this task and started none.
                let asked = used.lock().unwrap_or_else(|e| e.into_inner()).elapsed() < KEPT_IDLE;
                if asked && !sweeping.swap(true, Ordering::SeqCst) {
                    continue;
                }
                return;
            }
        });
    }
}

impl<T: Send + 'static> Default for Kept<T> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_kept_answer_goes_once_unasked_for_its_while() {
        let kept: Kept<u8> = Kept::new();
        kept.used();
        *kept.ready.lock().await = Some(1);
        tokio::time::sleep(KEPT_IDLE - SWEEP).await;
        assert_eq!(*kept.ready.lock().await, Some(1), "kept while asked for");
        kept.used();
        tokio::time::sleep(KEPT_IDLE - SWEEP).await;
        assert_eq!(*kept.ready.lock().await, Some(1), "kept from the last request");
        tokio::time::sleep(SWEEP * 3).await;
        assert_eq!(*kept.ready.lock().await, None, "let go");
        // Asked again: kept again, and let go again.
        kept.used();
        *kept.ready.lock().await = Some(2);
        tokio::time::sleep(KEPT_IDLE + SWEEP * 2).await;
        assert_eq!(*kept.ready.lock().await, None);
    }
}
