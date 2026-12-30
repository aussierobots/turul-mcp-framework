//! One HTTP exchange: what `HttpTransport` asks of whatever carries its requests.

use std::fmt;
use std::future::poll_fn;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures::StreamExt;
use http::{HeaderMap, Method, StatusCode};
use http_body::Body as _;
use turul_http::{Body, HttpClient, SendOptions};
use url::Url;

use crate::rt::{Instant, Rt};

/// Bounds a whole request, and the head of a reply that streams.
pub(crate) const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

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
    /// Errors if this cannot carry a request on the current runtime.
    fn ready(&self) -> crate::error::McpClientResult<()> {
        Ok(())
    }

    /// Sends `call` and returns once the reply's head has arrived. The error says why none did.
    async fn send(&self, call: Call) -> Result<Reply, String>;

    /// Where the work that goes with the replies runs.
    fn rt(&self) -> Rt;
}

/// reqwest, on tokio, or on the browser's `fetch`.
#[cfg(feature = "reqwest")]
#[derive(Debug)]
pub(crate) struct Reqwest(pub(crate) reqwest::Client);

#[cfg(feature = "reqwest")]
#[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
impl Exchange for Reqwest {
    #[cfg(not(target_arch = "wasm32"))]
    fn ready(&self) -> crate::error::McpClientResult<()> {
        super::require_tokio("the reqwest HTTP transport")
    }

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
            request = request.timeout(REQUEST_TIMEOUT);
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

/// An application's `HttpClient`, as the transport keeps it.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) type SharedClient = Arc<dyn HttpClient>;
/// A browser's client is not `Send`, and wasm32 has the one thread.
#[cfg(target_arch = "wasm32")]
pub(crate) type SharedClient = send_wrapper::SendWrapper<Arc<dyn HttpClient>>;

pub(crate) fn shared(client: Arc<dyn HttpClient>) -> SharedClient {
    #[cfg(not(target_arch = "wasm32"))]
    return client;
    #[cfg(target_arch = "wasm32")]
    return send_wrapper::SendWrapper::new(client);
}

/// turul-http: the application's own client.
pub(crate) struct Turul {
    pub(crate) client: SharedClient,
    pub(crate) rt: Rt,
    /// Sent with every request that does not set them itself.
    pub(crate) defaults: HeaderMap,
    pub(crate) timeout: Duration,
}

impl fmt::Debug for Turul {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Turul")
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

#[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
impl Exchange for Turul {
    async fn send(&self, call: Call) -> Result<Reply, String> {
        let mut request = http::Request::new(call.body.map_or_else(Body::empty, Body::full));
        *request.method_mut() = call.method;
        *request.uri_mut() = call
            .url
            .as_str()
            .parse()
            .map_err(|e| format!("invalid URL: {e}"))?;
        let headers = request.headers_mut();
        *headers = call.headers;
        for name in self.defaults.keys() {
            if !headers.contains_key(name) {
                for value in self.defaults.get_all(name) {
                    headers.append(name.clone(), value.clone());
                }
            }
        }
        // turul-http's deadline ends at the reply's head; the body's is kept here.
        let deadline = call
            .bounded_body
            .then(|| self.rt.now().checked_add(self.timeout))
            .flatten();
        let options = SendOptions {
            deadline,
            ..Default::default()
        };
        let response = self
            .client
            .send(request, options)
            .await
            .map_err(|e| e.to_string())?;
        let (head, body) = response.into_parts();
        Ok(Reply {
            status: head.status,
            headers: head.headers,
            body: data_of(body, self.rt.clone(), deadline),
        })
    }

    fn rt(&self) -> Rt {
        self.rt.clone()
    }
}

/// The data of `body`, ending in an error if it is still arriving at `deadline`.
fn data_of(body: Body, rt: Rt, deadline: Option<Instant>) -> BodyStream {
    let data = futures::stream::unfold(Some(body), move |body| {
        let rt = rt.clone();
        async move {
            let mut body = body?;
            loop {
                let next = poll_fn(|cx| Pin::new(&mut body).poll_frame(cx));
                let frame = match deadline {
                    None => next.await,
                    Some(deadline) => {
                        let left = deadline.saturating_duration_since(rt.now());
                        match rt.timeout(left, next).await {
                            Ok(frame) => frame,
                            Err(_) => {
                                let late = io::Error::from(io::ErrorKind::TimedOut);
                                return Some((Err(late), None));
                            }
                        }
                    }
                };
                match frame? {
                    Ok(frame) => {
                        if let Ok(data) = frame.into_data() {
                            return Some((Ok(data), Some(body)));
                        }
                    }
                    Err(e) => return Some((Err(io::Error::other(e)), None)),
                }
            }
        }
    });
    #[cfg(not(target_arch = "wasm32"))]
    return data.boxed();
    #[cfg(target_arch = "wasm32")]
    return data.boxed_local();
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use turul_http::http::{Request, Response};
    use turul_http::hyper::{Client, Server};
    use turul_rt::net::{Net, TcpListener};

    /// Answers at once, sends `first`, and `second` 600 ms later.
    async fn slow() -> (Server, Url) {
        let listener = TcpListener::bind(([127, 0, 0, 1], 0).into()).await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let server = Server::builder()
            .listener(listener)
            .handler(|_request: Request<Body>, _context| async {
                let (sender, body) = Body::channel(2, 64);
                turul_rt::RuntimeHandle::current().spawn(async move {
                    let runtime = turul_rt::RuntimeHandle::current();
                    sender.send(Bytes::from_static(b"first ")).await.ok();
                    runtime
                        .sleep_until(runtime.now() + Duration::from_millis(600))
                        .await;
                    sender.send(Bytes::from_static(b"second")).await.ok();
                });
                Response::new(body)
            })
            .build()
            .unwrap();
        (server, url.parse().unwrap())
    }

    /// The reply's body, sent with a timeout of 300 ms.
    async fn read(url: Url, bounded_body: bool) -> io::Result<String> {
        let connector = turul_http::TcpConnector::new(Net::current().unwrap());
        let exchange = Turul {
            client: Arc::new(Client::builder().connector(connector).build().unwrap()),
            rt: Rt::current(),
            defaults: HeaderMap::new(),
            timeout: Duration::from_millis(300),
        };
        let call = Call {
            method: Method::GET,
            url,
            headers: HeaderMap::new(),
            body: None,
            bounded_body,
        };
        exchange.send(call).await.unwrap().text().await
    }

    #[turul_rt::test(runtime = turul_rt_tokio::Runtime)]
    async fn the_timeout_covers_a_body_that_stalls() {
        let (server, url) = slow().await;
        let error = read(url, true).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        server.shutdown(Duration::ZERO).await;
    }

    #[turul_rt::test(runtime = turul_rt_tokio::Runtime)]
    async fn a_body_without_a_limit_outlives_the_timeout() {
        let (server, url) = slow().await;
        assert_eq!(read(url, false).await.unwrap(), "first second");
        server.shutdown(Duration::ZERO).await;
    }
}
