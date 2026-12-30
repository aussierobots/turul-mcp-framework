//! Where a server is in stopping, shared by its handler and whatever shuts it down.

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use bytes::Bytes;
use hyper::header::CONTENT_TYPE;
use hyper::{Response, StatusCode};
use turul_rt_core::{CancellationToken, CancelledFuture};

/// The message of the -32603 error a server that is shutting down answers with.
pub const SHUTTING_DOWN: &str = "server shutting down";

/// A server is running, then shutting down, then stopped.
#[derive(Default)]
pub struct Lifecycle {
    /// Listen streams get their result, and a request not yet read is refused.
    shutting_down: CancellationToken,
    /// Requests still running, and every later one, are answered with an error.
    stopped: CancellationToken,
    /// Requests and notification handlers running now.
    answering: Arc<AtomicUsize>,
}

/// Counts one of them for as long as it lives.
pub(crate) struct Answering(Arc<AtomicUsize>);

impl Drop for Answering {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Lifecycle {
    /// Starts shutting down.
    pub fn begin_shutdown(&self) {
        self.shutting_down.cancel();
    }

    /// Stops: nothing more is answered.
    pub fn stop(&self) {
        self.shutting_down.cancel();
        self.stopped.cancel();
    }

    /// How many requests and notification handlers are running.
    pub fn answering(&self) -> usize {
        self.answering.load(Ordering::SeqCst)
    }

    pub(crate) fn shutting_down(&self) -> CancelledFuture {
        self.shutting_down.cancelled()
    }

    pub(crate) fn is_shutting_down(&self) -> bool {
        self.shutting_down.is_cancelled()
    }

    pub(crate) fn stopped(&self) -> CancelledFuture {
        self.stopped.cancelled()
    }

    pub(crate) fn is_stopped(&self) -> bool {
        self.stopped.is_cancelled()
    }

    pub(crate) fn enter(&self) -> Answering {
        self.answering.fetch_add(1, Ordering::SeqCst);
        Answering(Arc::clone(&self.answering))
    }

    /// Counts `work` as running until it ends, and drops it if the server stops first.
    pub(crate) fn run<F>(&self, work: F) -> impl Future<Output = ()> + Send + use<F>
    where
        F: Future<Output = ()> + Send,
    {
        let answering = self.enter();
        let stopped = self.stopped();
        async move {
            let _answering = answering;
            tokio::select! {
                biased;
                () = stopped => {}
                () = work => {}
            }
        }
    }
}

/// The answer to a request the server will not take: HTTP 503 with a -32603 error. Its id is
/// null, because the request was not read.
pub(crate) fn refusal() -> Response<Bytes> {
    let error = turul_rpc::JsonRpcError::new(
        None,
        turul_rpc::error::JsonRpcErrorObject::internal_error(Some(SHUTTING_DOWN.to_string())),
    );
    let body = serde_json::to_vec(&error).unwrap_or_default();
    let mut response = Response::new(Bytes::from(body));
    *response.status_mut() = StatusCode::SERVICE_UNAVAILABLE;
    response.headers_mut().insert(
        CONTENT_TYPE,
        hyper::header::HeaderValue::from_static("application/json"),
    );
    response
}
