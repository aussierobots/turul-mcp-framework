//! On a backend other than Tokio, what is built on reqwest returns an error rather
//! than panic.

#![cfg(all(feature = "reqwest", feature = "http", feature = "sse"))]
#![allow(deprecated)] // the SSE transport (SEP-2596) still has to refuse

use turul_mcp_client::transport::http::HttpTransport;
use turul_mcp_client::transport::{SseTransport, Transport};

fn assert_names(error: turul_mcp_client::McpClientError, part: &str) {
    let error = error.to_string();
    assert!(error.contains(part), "{error}");
    assert!(error.contains("Tokio backend"), "{error}");
}

#[turul_rt::test(runtime = turul_rt_native::Runtime)]
async fn the_reqwest_http_transport_names_itself_and_tokio() {
    let transport = HttpTransport::new("http://127.0.0.1:1/mcp").unwrap();
    assert_names(transport.connect().await.unwrap_err(), "reqwest");
}

#[turul_rt::test(runtime = turul_rt_native::Runtime)]
async fn the_sse_transport_names_itself_and_tokio() {
    let transport = SseTransport::new("http://127.0.0.1:1/sse").unwrap();
    assert_names(transport.connect().await.unwrap_err(), "reqwest");
}

#[cfg(feature = "oauth-client-credentials")]
#[turul_rt::test(runtime = turul_rt_native::Runtime)]
async fn client_credentials_name_themselves_and_tokio() {
    use turul_http::hyper::Client;
    use turul_http::{HttpClient, TcpConnector};
    use turul_mcp_client::oauth_client_credentials::ClientCredentials;
    use turul_rt::net::Net;

    let connector = TcpConnector::new(Net::current().unwrap());
    let client: std::sync::Arc<dyn HttpClient> =
        std::sync::Arc::new(Client::builder().connector(connector).build().unwrap());
    // The requests go on turul-http; only the token requests are reqwest's.
    let transport = HttpTransport::with_http_client("http://127.0.0.1:1/mcp", client)
        .unwrap()
        .with_oauth_client_credentials(ClientCredentials::client_secret(
            "http://127.0.0.1:1",
            "client",
            "secret",
        ))
        .unwrap();
    assert_names(transport.connect().await.unwrap_err(), "client credentials");
}
