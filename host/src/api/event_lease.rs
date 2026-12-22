//! Per-hub admission for event and terminal streams, shared by HTTP and channels.

use std::sync::Arc;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// Bounds receiver/catch-up allocations without waiting on the event publisher.
pub(crate) const MAX_EVENT_STREAMS: usize = 64;

pub(crate) struct EventLeases(Arc<Semaphore>);

impl Default for EventLeases {
    fn default() -> Self {
        Self(Arc::new(Semaphore::new(MAX_EVENT_STREAMS)))
    }
}

impl EventLeases {
    pub(crate) fn acquire(&self) -> Result<OwnedSemaphorePermit, EventLeaseExhausted> {
        self.0.clone().try_acquire_owned().map_err(|_| EventLeaseExhausted)
    }
}

#[derive(Debug)]
pub(crate) struct EventLeaseExhausted;

impl std::fmt::Display for EventLeaseExhausted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("too many event streams")
    }
}

impl std::error::Error for EventLeaseExhausted {}
