//! The runtime the wire suites run on: Tokio, or with `TURUL_TEST_BACKEND=native` the
//! native backend.

use std::future::Future;
use std::io;
use std::time::Duration;

use turul_rt::testing::{TestOptions, TestRuntime};

pub enum Runtime {
    Tokio(turul_rt_tokio::Runtime),
    /// The Tokio reactor is for the test's own HTTP client, on the test thread only: the
    /// server's tasks run on native workers, where Tokio is not there to be used.
    Native(turul_rt_native::Runtime, tokio::runtime::Runtime),
}

impl TestRuntime for Runtime {
    fn new(options: &TestOptions) -> io::Result<Self> {
        match std::env::var("TURUL_TEST_BACKEND").as_deref() {
            Err(_) | Ok("tokio") => Ok(Self::Tokio(TestRuntime::new(options)?)),
            Ok("native") => {
                let reactor = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(1)
                    .enable_all()
                    .build()?;
                Ok(Self::Native(TestRuntime::new(options)?, reactor))
            }
            Ok(other) => Err(io::Error::other(format!(
                "TURUL_TEST_BACKEND is `tokio` or `native`, not `{other}`"
            ))),
        }
    }

    fn block_on<F: Future>(&self, future: F) -> F::Output {
        match self {
            Self::Tokio(runtime) => TestRuntime::block_on(runtime, future),
            Self::Native(runtime, reactor) => {
                let _reactor = reactor.enter();
                TestRuntime::block_on(runtime, future)
            }
        }
    }
}

/// A sleep on whichever backend the caller runs on.
#[allow(dead_code)]
pub async fn sleep(duration: Duration) {
    let runtime = turul_rt::RuntimeHandle::current();
    runtime.sleep_until(runtime.now() + duration).await;
}
