//! The client over turul-http, with the same suite over reqwest beside it.
#![cfg(all(
    not(target_arch = "wasm32"),
    any(feature = "client-bilingual", feature = "client-2026-07-28-only")
))]

use std::future::ready;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::StreamExt;
use futures_rustls::rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use futures_rustls::rustls::{ClientConfig as TlsClient, RootCertStore, ServerConfig, crypto};
use serde_json::json;
use turul_http::http::{Request, Response};
use turul_http::hyper::{Client, Server};
use turul_http::tls::{TlsConnector, TlsListener};
use turul_http::{Body, HttpClient, HttpError, SendOptions, TcpConnector};
use turul_mcp_client::config::ClientConfig;
use turul_mcp_client::transport::HttpTransport;
use turul_mcp_client::{McpClient, McpClientBuilder, McpClientError, Transport};
use turul_mcp_derive::McpTool;
use turul_mcp_server::prelude::*;
use turul_mcp_server::turul_http_mcp_server::notification_bridge::SharedNotificationBroadcaster;
use turul_rt::net::{Net, TcpListener};
use turul_rt::{BoxFuture, RuntimeHandle};

#[derive(McpTool, Clone, Default)]
#[tool(name = "echo", description = "Echoes", output = String)]
struct Echo {
    #[param(description = "What to echo")]
    message: String,
}

impl Echo {
    async fn execute(&self, _session: Option<SessionContext>) -> McpResult<String> {
        Ok(self.message.clone())
    }
}

/// Reports progress, which makes the reply a stream.
#[derive(McpTool, Clone, Default)]
#[tool(name = "progress", description = "Reports progress", output = String)]
struct Progress {}

impl Progress {
    async fn execute(&self, session: Option<SessionContext>) -> McpResult<String> {
        session
            .expect("a session")
            .notify_request_progress(0.5, Some(1.0))
            .await;
        Ok("done".into())
    }
}

/// Tells every listen stream that the resources changed.
#[derive(McpTool, Clone, Default)]
#[tool(name = "emit", description = "Announces a change", output = String)]
struct Emit {}

impl Emit {
    async fn execute(&self, session: Option<SessionContext>) -> McpResult<String> {
        let broadcaster = session
            .expect("a session")
            .broadcaster
            .as_ref()
            .and_then(|any| any.downcast_ref::<SharedNotificationBroadcaster>())
            .expect("a broadcaster")
            .clone();
        broadcaster
            .broadcast_to_all_sessions(turul_rpc::JsonRpcNotification::new_no_params(
                "notifications/resources/list_changed".to_string(),
            ))
            .await
            .ok();
        Ok("sent".into())
    }
}

fn server() -> McpServer {
    McpServer::builder()
        .name("over-turul")
        .version("0.5.0")
        .tool(Echo::default())
        .tool(Progress::default())
        .tool(Emit::default())
        .with_resources()
        .shutdown_grace(Duration::from_secs(1))
        .build()
        .unwrap()
}

async fn listener() -> (TcpListener, u16) {
    let listener = TcpListener::bind(([127, 0, 0, 1], 0).into()).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    (listener, port)
}

/// A client of turul-http's, on the current runtime.
fn turul_client() -> Arc<dyn HttpClient> {
    let connector = TcpConnector::new(Net::current().unwrap());
    Arc::new(Client::builder().connector(connector).build().unwrap())
}

fn builder(url: &str) -> McpClientBuilder {
    McpClientBuilder::new().with_url(url).unwrap()
}

async fn suite(client: McpClient) {
    let runtime = RuntimeHandle::current();
    client.connect().await.expect("connect");

    assert_eq!(client.list_tools().await.unwrap().len(), 3);

    let echoed = client
        .call_tool("echo", json!({ "message": "hello" }))
        .await
        .unwrap();
    assert!(serde_json::to_string(&echoed).unwrap().contains("hello"));

    let mut seen = Vec::new();
    let done = client
        .call_tool_with_progress("progress", json!({}), json!("p"), |p| seen.push(p))
        .await
        .unwrap();
    assert!(serde_json::to_string(&done).unwrap().contains("done"));
    assert!(!seen.is_empty(), "no progress arrived");

    let mut stream = client
        .subscriptions_listen(json!({ "resourcesListChanged": true }))
        .await
        .unwrap();
    client.call_tool("emit", json!({})).await.unwrap();
    let event = runtime
        .timeout(Duration::from_secs(5), stream.next())
        .await
        .expect("a notification")
        .expect("an open stream");
    assert_eq!(event["method"], "notifications/resources/list_changed");
    drop(stream);

    let refused = client.call_tool("nothing", json!({})).await.unwrap_err();
    assert!(refused.to_string().contains("nothing"), "{refused}");

    client.disconnect().await.unwrap();
}

#[turul_rt::test(runtime = turul_rt_tokio::Runtime)]
async fn the_suite_over_reqwest() {
    let (listener, port) = listener().await;
    let server = server().serve(listener).await.unwrap();
    let url = format!("http://127.0.0.1:{port}/mcp");
    suite(builder(&url).build().unwrap()).await;
    server.shutdown().await;
}

#[turul_rt::test(runtime = turul_rt_tokio::Runtime)]
async fn the_suite_over_turul_http() {
    let (listener, port) = listener().await;
    let server = server().serve(listener).await.unwrap();
    let url = format!("http://127.0.0.1:{port}/mcp");
    let client = builder(&url).http_client(turul_client()).build().unwrap();
    suite(client).await;
    server.shutdown().await;
}

#[turul_rt::test(runtime = turul_rt_native::Runtime)]
async fn the_suite_over_turul_http_on_the_native_backend() {
    let (listener, port) = listener().await;
    let server = server().serve(listener).await.unwrap();
    let url = format!("http://127.0.0.1:{port}/mcp");
    let client = builder(&url).http_client(turul_client()).build().unwrap();
    suite(client).await;
    server.shutdown().await;
}

/// Forwards to `port`, counting the connections it takes.
async fn counting_proxy(port: u16) -> (u16, Arc<AtomicUsize>) {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let own = listener.local_addr().unwrap().port();
    let count = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&count);
    tokio::spawn(async move {
        while let Ok((mut from, _)) = listener.accept().await {
            counted.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                let mut to = tokio::net::TcpStream::connect(("127.0.0.1", port))
                    .await
                    .unwrap();
                tokio::io::copy_bidirectional(&mut from, &mut to).await.ok();
            });
        }
    });
    (own, count)
}

/// A call that was answered with a stream leaves its connection for the next one.
async fn a_streamed_reply_leaves_its_connection(client: McpClient, count: Arc<AtomicUsize>) {
    client.connect().await.unwrap();
    let call = async || {
        client
            .call_tool_with_progress("progress", json!({}), json!("p"), |_| {})
            .await
            .unwrap();
        let runtime = RuntimeHandle::current();
        runtime
            .sleep_until(runtime.now() + Duration::from_millis(200))
            .await;
    };
    call().await;
    let opened = count.load(Ordering::SeqCst);
    for _ in 0..3 {
        call().await;
    }
    assert_eq!(count.load(Ordering::SeqCst), opened, "new connections");
    client.disconnect().await.unwrap();
}

#[turul_rt::test(runtime = turul_rt_tokio::Runtime)]
async fn a_streamed_reply_leaves_its_connection_over_reqwest() {
    let (listener, port) = listener().await;
    let server = server().serve(listener).await.unwrap();
    let (proxy, count) = counting_proxy(port).await;
    let url = format!("http://127.0.0.1:{proxy}/mcp");
    a_streamed_reply_leaves_its_connection(builder(&url).build().unwrap(), count).await;
    server.shutdown().await;
}

#[turul_rt::test(runtime = turul_rt_tokio::Runtime)]
async fn a_streamed_reply_leaves_its_connection_over_turul_http() {
    let (listener, port) = listener().await;
    let server = server().serve(listener).await.unwrap();
    let (proxy, count) = counting_proxy(port).await;
    let url = format!("http://127.0.0.1:{proxy}/mcp");
    let client = builder(&url).http_client(turul_client()).build().unwrap();
    a_streamed_reply_leaves_its_connection(client, count).await;
    server.shutdown().await;
}

/// A server's configuration with a fresh certificate for `localhost`, and a client's that
/// trusts it.
fn tls() -> (Arc<ServerConfig>, Arc<TlsClient>) {
    let made = rcgen::generate_simple_self_signed(["localhost".to_owned()]).unwrap();
    let certificate = made.cert.der().clone();
    let key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(made.signing_key.serialize_der()));
    let provider = Arc::new(crypto::aws_lc_rs::default_provider());
    let server = ServerConfig::builder_with_provider(Arc::clone(&provider))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![certificate.clone()], key)
        .unwrap();
    let mut roots = RootCertStore::empty();
    roots.add(certificate).unwrap();
    let client = TlsClient::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    (Arc::new(server), Arc::new(client))
}

#[turul_rt::test(runtime = turul_rt_tokio::Runtime)]
async fn the_suite_over_https_with_turul_http() {
    let (server_tls, client_tls) = tls();
    let (listener, port) = listener().await;
    let running = server().start().await.unwrap();
    let https = Server::builder()
        .listener(TlsListener::new(listener, server_tls).unwrap())
        .handler(running.handler())
        .build()
        .unwrap();
    let connector = TlsConnector::new(Net::current().unwrap(), client_tls).unwrap();
    let client = Arc::new(Client::builder().connector(connector).build().unwrap());
    let url = format!("https://localhost:{port}/mcp");
    suite(builder(&url).http_client(client).build().unwrap()).await;
    https.shutdown(Duration::from_secs(1)).await;
    running.shutdown().await;
}

#[turul_rt::test(runtime = turul_rt_tokio::Runtime)]
async fn a_redirect_is_an_error_with_turul_http() {
    let (listener, port) = listener().await;
    let server = Server::builder()
        .listener(listener)
        .handler(|_request: Request<Body>, _context| async {
            Response::builder()
                .status(302)
                .header("location", "http://127.0.0.1:9/mcp")
                .body(Body::empty())
                .unwrap()
        })
        .build()
        .unwrap();
    let url = format!("http://127.0.0.1:{port}/mcp");
    let client = builder(&url).http_client(turul_client()).build().unwrap();
    let error = client.connect().await.unwrap_err().to_string();
    assert!(error.contains("302"), "{error}");
    server.shutdown(Duration::ZERO).await;
}

#[turul_rt::test(runtime = turul_rt_tokio::Runtime)]
async fn configured_headers_go_with_a_request_and_give_way_to_the_transports_own() {
    let seen: Arc<Mutex<Vec<turul_http::HeaderMap>>> = Arc::default();
    let (listener, port) = listener().await;
    let record = Arc::clone(&seen);
    let server = Server::builder()
        .listener(listener)
        .handler(move |request: Request<Body>, _context| {
            record.lock().unwrap().push(request.headers().clone());
            async { Response::builder().status(500).body(Body::empty()).unwrap() }
        })
        .build()
        .unwrap();

    let mut config = ClientConfig::default();
    config.connection.user_agent = Some("an-app/1".into());
    config.connection.headers = Some(
        [
            ("x-app".to_string(), "yes".to_string()),
            ("mcp-protocol-version".to_string(), "bogus".to_string()),
        ]
        .into(),
    );
    let url = format!("http://127.0.0.1:{port}/mcp");
    let client = builder(&url)
        .with_config(config)
        .http_client(turul_client())
        .build()
        .unwrap();
    client.connect().await.unwrap_err();

    let headers = seen.lock().unwrap()[0].clone();
    assert_eq!(headers["x-app"], "yes");
    assert_eq!(headers["user-agent"], "an-app/1");
    let versions: Vec<_> = headers.get_all("mcp-protocol-version").iter().collect();
    assert_eq!(versions.len(), 1, "{versions:?}");
    assert_ne!(versions[0], "bogus");
    server.shutdown(Duration::ZERO).await;
}

/// Answers with one message, then waits for the client to go away. `gone` hears of it.
async fn silent_stream() -> (Server, String, tokio::sync::mpsc::UnboundedReceiver<()>) {
    let (gone, heard) = tokio::sync::mpsc::unbounded_channel();
    let (listener, port) = listener().await;
    let server = Server::builder()
        .listener(listener)
        .handler(move |_request: Request<Body>, _context| {
            let gone = gone.clone();
            async move {
                let (sender, body) = Body::channel(1, 64);
                RuntimeHandle::current().spawn(async move {
                    sender.send("data: 1\n\n".into()).await.ok();
                    sender.closed().await;
                    gone.send(()).ok();
                });
                Response::new(body)
            }
        })
        .build()
        .unwrap();
    (server, format!("http://127.0.0.1:{port}/mcp"), heard)
}

/// Dropping a stream closes its connection, with nothing more from the server.
async fn dropping_a_stream_closes_it(server: Server, transport: HttpTransport, gone: Gone) {
    let mut gone = gone;
    transport.connect().await.unwrap();
    let mut messages = transport
        .send_request_streaming(json!({ "method": "subscriptions/listen", "params": {} }))
        .await
        .unwrap();
    assert_eq!(messages.next().await, Some(json!(1)));
    drop(messages);
    RuntimeHandle::current()
        .timeout(Duration::from_secs(5), gone.recv())
        .await
        .expect("the server never saw the connection close");
    server.shutdown(Duration::ZERO).await;
}

type Gone = tokio::sync::mpsc::UnboundedReceiver<()>;

#[turul_rt::test(runtime = turul_rt_tokio::Runtime)]
async fn dropping_a_stream_closes_it_over_reqwest() {
    let (server, url, gone) = silent_stream().await;
    dropping_a_stream_closes_it(server, HttpTransport::new(&url).unwrap(), gone).await;
}

#[turul_rt::test(runtime = turul_rt_tokio::Runtime)]
async fn dropping_a_stream_closes_it_over_turul_http() {
    let (server, url, gone) = silent_stream().await;
    let transport = HttpTransport::with_http_client(&url, turul_client()).unwrap();
    dropping_a_stream_closes_it(server, transport, gone).await;
}

#[turul_rt::test(runtime = turul_rt_native::Runtime)]
async fn dropping_a_stream_closes_it_on_the_native_backend() {
    let (server, url, gone) = silent_stream().await;
    let transport = HttpTransport::with_http_client(&url, turul_client()).unwrap();
    dropping_a_stream_closes_it(server, transport, gone).await;
}

/// An `HttpClient` that is never asked anything.
struct Unused;

impl HttpClient for Unused {
    fn send(
        &self,
        _request: Request<Body>,
        _options: SendOptions,
    ) -> BoxFuture<'static, Result<Response<Body>, HttpError>> {
        Box::pin(ready(Err(HttpError::Cancelled)))
    }
}

fn refusal(builder: McpClientBuilder) -> String {
    match builder.build() {
        Err(McpClientError::Config(why)) => why,
        Err(other) => panic!("expected a configuration error, got {other}"),
        Ok(_) => panic!("expected a configuration error"),
    }
}

#[tokio::test]
async fn build_says_what_is_wrong_instead_of_panicking() {
    let why = refusal(McpClientBuilder::new());
    assert!(why.contains("with_url"), "{why}");

    let why = refusal(builder("http://127.0.0.1:9/mcp").http_client(Arc::new(Unused)));
    assert!(why.contains("turul-rt"), "{why}");

    let why = refusal(builder("http://127.0.0.1:9/sse").http_client(Arc::new(Unused)));
    assert!(why.contains("reqwest"), "{why}");
}

#[turul_rt::test(runtime = turul_rt_tokio::Runtime)]
async fn credentials_in_the_url_are_refused_rather_than_left_out() {
    let why = refusal(builder("http://user:secret@127.0.0.1:9/mcp").http_client(Arc::new(Unused)));
    assert!(why.contains("Authorization"), "{why}");
    assert!(!why.contains("secret"), "{why}");
}
