//! Timers on the runtime this build uses: Tokio for 2025-11-25, the current
//! `turul-rt` runtime for 2026-07-28.

use std::time::Duration;

pub(crate) async fn sleep(duration: Duration) {
    #[cfg(feature = "protocol-2025-11-25")]
    tokio::time::sleep(duration).await;
    #[cfg(feature = "protocol-2026-07-28")]
    {
        let runtime = turul_rt_core::RuntimeHandle::current();
        runtime.sleep_until(runtime.now() + duration).await;
    }
}
