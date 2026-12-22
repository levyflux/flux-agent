//! flux-agent: remembers, for one whole turn, that a model other than the
//! configured one answered.
//!
//! The upstream fallback record describes only the latest accepted response,
//! so it forgets a fallback once the primary answers again. A decision can
//! still rest on what the fallback wrote earlier in the turn, so this mark is
//! never cleared within the turn.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Shared by a turn and the delegates it waits for.
#[derive(Clone, Debug, Default)]
pub struct FallbackMark(Arc<AtomicBool>);

tokio::task_local! {
    static MARK: FallbackMark;
}

impl FallbackMark {
    /// The running turn's mark, or a new one outside a turn.
    #[must_use]
    pub fn current_or_new() -> Self {
        MARK.try_with(Clone::clone).unwrap_or_default()
    }

    /// Run `future` under this mark. Spawned tasks do not inherit it, so carry
    /// it into them with this.
    pub async fn scope<F: Future>(self, future: F) -> F::Output {
        MARK.scope(self, future).await
    }
}

/// Record that a fallback model answered. Does nothing outside a turn.
pub(crate) fn mark() {
    let _ = MARK.try_with(|mark| mark.0.store(true, Ordering::Release));
}

/// Whether a fallback model answered at any point in the running turn.
#[must_use]
pub fn fallback_used() -> bool {
    MARK.try_with(|mark| mark.0.load(Ordering::Acquire))
        .unwrap_or(false)
}
