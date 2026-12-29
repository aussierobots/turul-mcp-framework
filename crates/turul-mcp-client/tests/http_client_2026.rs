//! The client over turul-http, with the same suite over reqwest beside it.
#![cfg(all(
    not(target_arch = "wasm32"),
    any(feature = "client-bilingual", feature = "client-2026-07-28-only")
))]

use std::future::ready;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_rustls::rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use futures_rustls::rustls::{ClientConfig as TlsClient, RootCertStore, ServerConfig, crypto};
use serde_json::json;
use turul_http::http::{Request, Response};
use turul_http::hyper::{Client, Server};
use turul_http::tls::{TlsConnector, TlsListener};
use turul_http::{Body, HttpClient, HttpError, SendOptions, TcpConnector};
use turul_mcp_client::config::ClientConfig;
use turul_mcp_client::{McpClient, McpClientBuilder, McpClientError};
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
