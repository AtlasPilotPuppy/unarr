//! For the tests that read back what is traced under a scoped subscriber
//! (`set_default`, `with_default`). Included with `#[path]` by the other
//! crates' tests.

use tracing::level_filters::LevelFilter;
use tracing_subscriber::layer::SubscriberExt;

/// Call it before the test makes its subscriber.
///
/// `tracing` caches for the whole process whether a callsite is of
/// interest. While one dispatcher at most is registered, a callsite reached
/// for the first time asks only the current thread's: a test running
/// beside, without a subscriber, caches "never" and the line is lost to the
/// test that listens. Two dispatchers that are never dropped end that:
/// every callsite asks them all, and one that wants nothing with one that
/// wants everything always make "sometimes", so each event asks its own
/// thread's subscriber. The one that wants nothing goes first: while it is
/// alone the maximum level is off, and no callsite registers.
pub fn never_cache_interest() {
    static KEPT: std::sync::Once = std::sync::Once::new();
    KEPT.call_once(|| {
        let nothing = tracing_subscriber::registry().with(LevelFilter::OFF);
        std::mem::forget(tracing::Dispatch::new(nothing));
        std::mem::forget(tracing::Dispatch::new(tracing_subscriber::registry()));
    });
}
