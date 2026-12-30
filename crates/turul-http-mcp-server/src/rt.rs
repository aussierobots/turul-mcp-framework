//! Tasks and timers on the runtime this build uses: Tokio for 2025-11-25, the current
//! `turul-rt` runtime for 2026-07-28.

use std::future::Future;
use std::time::Duration;

/// Spawns a task that keeps running on its own.
pub(crate) fn spawn(future: impl Future<Output = ()> + Send + 'static) {
    #[cfg(feature = "protocol-2025-11-25")]
    drop(tokio::spawn(future));
    #[cfg(feature = "protocol-2026-07-28")]
    drop(turul_rt_core::RuntimeHandle::current().spawn(future));
}

/// Returns the future's output, or `None` when `limit` passes first.
pub(crate) async fn timeout<F: Future>(limit: Duration, future: F) -> Option<F::Output> {
    #[cfg(feature = "protocol-2025-11-25")]
    return tokio::time::timeout(limit, future).await.ok();
    #[cfg(feature = "protocol-2026-07-28")]
    return turul_rt_core::RuntimeHandle::current()
        .timeout(limit, future)
        .await
        .ok();
}

pub(crate) async fn sleep(duration: Duration) {
    #[cfg(feature = "protocol-2025-11-25")]
    tokio::time::sleep(duration).await;
    #[cfg(feature = "protocol-2026-07-28")]
    {
        let runtime = turul_rt_core::RuntimeHandle::current();
        runtime.sleep_until(runtime.now() + duration).await;
    }
}
