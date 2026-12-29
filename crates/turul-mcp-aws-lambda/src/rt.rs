//! Runs an invocation, and the body it answers with, inside the server's `turul-rt` runtime.
//! `lambda_runtime` polls both in tasks of its own, which carry no runtime handle.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use turul_rt_core::{RuntimeHandle, TaskScope};

/// The runtime a server started on, and the owner of what it runs beside its requests.
#[derive(Clone)]
pub(crate) struct ServerRuntime {
    pub handle: RuntimeHandle,
    /// Held so that the work lives as long as a handler does.
    pub _scope: Arc<TaskScope>,
}

/// A future or a body that is polled, and dropped, with `runtime` current.
pub(crate) struct InRuntime<T> {
    runtime: Option<ServerRuntime>,
    inner: Option<Pin<Box<T>>>,
}

impl<T> InRuntime<T> {
    pub(crate) fn new(runtime: Option<ServerRuntime>, inner: T) -> Self {
        Self {
            runtime,
            inner: Some(Box::pin(inner)),
        }
    }

    fn inner(&mut self) -> Pin<&mut T> {
        self.inner.as_mut().expect("only `drop` takes it").as_mut()
    }
}

impl<F: Future> Future for InRuntime<F> {
    type Output = F::Output;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let runtime = self.runtime.clone();
        let _entered = runtime.as_ref().map(|r| r.handle.enter());
        self.inner().poll(cx)
    }
}

impl<B: http_body::Body> http_body::Body for InRuntime<B> {
    type Data = B::Data;
    type Error = B::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
        let runtime = self.runtime.clone();
        let _entered = runtime.as_ref().map(|r| r.handle.enter());
        self.inner().poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.inner.as_ref().is_none_or(|b| b.is_end_stream())
    }

    fn size_hint(&self) -> http_body::SizeHint {
        self.inner
            .as_ref()
            .map_or_else(Default::default, |b| b.size_hint())
    }
}

impl<T> Drop for InRuntime<T> {
    fn drop(&mut self) {
        let _entered = self.runtime.as_ref().map(|r| r.handle.enter());
        self.inner = None;
    }
}
