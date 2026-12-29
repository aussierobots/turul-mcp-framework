//! One HTTP exchange: what `HttpTransport` asks of whatever carries its requests.

use std::fmt;
use std::io;

use bytes::Bytes;
use futures::StreamExt;
use http::{HeaderMap, Method, StatusCode};
use url::Url;

use crate::rt::Rt;

/// A reply's body as it arrives.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) type BodyStream = futures::stream::BoxStream<'static, io::Result<Bytes>>;
#[cfg(target_arch = "wasm32")]
pub(crate) type BodyStream = futures::stream::LocalBoxStream<'static, io::Result<Bytes>>;

/// A request to send.
#[derive(Clone, Debug)]
pub(crate) struct Call {
    pub(crate) method: Method,
    pub(crate) url: Url,
    pub(crate) headers: HeaderMap,
    pub(crate) body: Option<Bytes>,
    /// Whether the transport's timeout covers the reply's body too. A listen stream's has no
    /// limit.
    pub(crate) bounded_body: bool,
}

/// A reply whose head has arrived.
pub(crate) struct Reply {
    pub(crate) status: StatusCode,
    pub(crate) headers: HeaderMap,
    pub(crate) body: BodyStream,
}

impl Reply {
    /// Reads the whole body as text.
    pub(crate) async fn text(mut self) -> io::Result<String> {
        let mut all = Vec::new();
        while let Some(chunk) = self.body.next().await {
            all.extend_from_slice(&chunk?);
        }
        Ok(String::from_utf8_lossy(&all).into_owned())
    }

    /// The value of the header `name`, when it is text.
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|value| value.to_str().ok())
    }
}

/// What carries a transport's requests.
#[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
pub(crate) trait Exchange: fmt::Debug + Send + Sync {
    /// Sends `call` and returns once the reply's head has arrived. The error says why none did.
    async fn send(&self, call: Call) -> Result<Reply, String>;

    /// Where the work that goes with the replies runs.
    fn rt(&self) -> Rt;
}

/// reqwest, on tokio, or on the browser's `fetch`.
#[derive(Debug)]
pub(crate) struct Reqwest(pub(crate) reqwest::Client);

#[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
impl Exchange for Reqwest {
    async fn send(&self, call: Call) -> Result<Reply, String> {
        let mut request = self.0.request(call.method, call.url).headers(call.headers);
        if let Some(body) = call.body {
            request = request.body(body);
        }
        // The client's own timeout covers the whole body; this one stays open until dropped.
        #[cfg(not(target_arch = "wasm32"))]
        if !call.bounded_body {
            request = request.timeout(std::time::Duration::MAX);
        }
        // fetch has no client-level timeout; this one aborts the whole reply.
        #[cfg(target_arch = "wasm32")]
        if call.bounded_body {
            request = request.timeout(super::http::REQUEST_TIMEOUT);
        }
        let response = request.send().await.map_err(|e| e.to_string())?;
        let status = response.status();
        let headers = response.headers().clone();
        let body = response.bytes_stream().map(|r| r.map_err(io::Error::other));
        #[cfg(not(target_arch = "wasm32"))]
        let body = body.boxed();
        #[cfg(target_arch = "wasm32")]
        let body = body.boxed_local();
        Ok(Reply {
            status,
            headers,
            body,
        })
    }

    fn rt(&self) -> Rt {
        Rt::ambient()
    }
}
