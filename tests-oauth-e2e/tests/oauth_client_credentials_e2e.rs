//! The OAuth Client Credentials flow end to end: `turul-mcp-client` obtains a
//! token from a wiremock authorization server and presents it to a real
//! `turul-mcp-oauth` resource server.
//!
//! Lives outside `turul-mcp-client` because it is the only place the client and
//! the resource server meet. As a client dev-dependency, `turul-mcp-oauth`
//! would enable its own crypto backend whichever one the client selected, and a
//! wrong selection would be hidden instead of failing here.

use std::sync::{Arc, LazyLock};

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use jsonwebtoken::{Algorithm, EncodingKey};
use serde_json::json;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

use turul_mcp_client::oauth_client_credentials::ClientCredentials;
use turul_mcp_oauth::{
    OAuthResourceMiddleware, ProtectedResourceMetadata, WellKnownOAuthHandler, hardened_validator,
};
use turul_mcp_server::prelude::*;

const CLIENT_ID: &str = "svc client";
const SECRET: &str = "s3cr:et/é";
const KID: &str = "kid-1";

/// (signing key DER, JWKS n, JWKS e)
static RSA_KEY: LazyLock<(Vec<u8>, String, String)> = LazyLock::new(|| {
    use rsa::pkcs1::EncodeRsaPrivateKey;
    use rsa::traits::PublicKeyParts;
    let private = rsa::PrivateKey::new(&mut rand::rngs::ThreadRng::default(), 2048).unwrap();
    let der = private.to_pkcs1_der().unwrap().as_bytes().to_vec();
    let public = rsa::PublicKey::from(&private);
    let n = URL_SAFE_NO_PAD.encode(be_bytes(public.n().as_ref()));
    let e = URL_SAFE_NO_PAD.encode(be_bytes(public.e()));
    (der, n, e)
});

fn be_bytes(v: &crypto_bigint::BoxedUint) -> Vec<u8> {
    let bytes = v.to_be_bytes();
    let first = bytes
        .iter()
        .position(|b| *b != 0)
        .unwrap_or(bytes.len().saturating_sub(1));
    bytes[first..].to_vec()
}

fn signing_key() -> EncodingKey {
    EncodingKey::from_rsa_der(&RSA_KEY.0)
}

fn token_ok(token: &str, expires_in: Option<u64>) -> ResponseTemplate {
    let mut body = json!({"access_token": token, "token_type": "Bearer"});
    if let Some(e) = expires_in {
        body["expires_in"] = json!(e);
    }
    ResponseTemplate::new(200).set_body_json(body)
}

fn form(req: &Request) -> std::collections::HashMap<String, String> {
    url::form_urlencoded::parse(&req.body)
        .into_owned()
        .collect()
}

#[derive(turul_mcp_derive::McpTool, Clone, Default)]
#[tool(name = "echo", description = "Echo")]
struct Echo {
    message: String,
}
impl Echo {
    async fn execute(&self, _s: Option<SessionContext>) -> McpResult<String> {
        Ok(self.message.clone())
    }
}

/// An authorization server that checks the client secret and issues RS256
/// tokens for `resource`, served from `as_server`.
struct Issuer {
    issuer: String,
    resource: String,
}
impl Respond for Issuer {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let expected = format!(
            "Basic {}",
            STANDARD.encode(format!(
                "{}:{}",
                url::form_urlencoded::byte_serialize(CLIENT_ID.as_bytes()).collect::<String>(),
                url::form_urlencoded::byte_serialize(SECRET.as_bytes()).collect::<String>()
            ))
        );
        let auth = req
            .headers
            .get("authorization")
            .map(|v| v.to_str().unwrap());
        let f = form(req);
        if auth != Some(expected.as_str())
            || f.get("grant_type").map(String::as_str) != Some("client_credentials")
            || f.get("resource") != Some(&self.resource)
        {
            return ResponseTemplate::new(401).set_body_json(json!({"error": "invalid_client"}));
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let claims = json!({
            "iss": self.issuer, "sub": CLIENT_ID, "aud": self.resource,
            "iat": now, "exp": now + 600, "scope": f.get("scope").cloned().unwrap_or_default(),
        });
        let mut h = jsonwebtoken::Header::new(Algorithm::RS256);
        h.kid = Some(KID.into());
        let token = jsonwebtoken::encode(&h, &claims, &signing_key()).unwrap();
        token_ok(&token, Some(600))
    }
}

#[turul_rt::test(runtime = turul_rt_tokio::Runtime)]
async fn list_tools_through_the_full_flow_on_a_real_resource_server() {
    let as_server = MockServer::start().await;
    let issuer = as_server.uri();
    Mock::given(method("GET"))
        .and(path("/.well-known/oauth-authorization-server"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "issuer": issuer,
            "token_endpoint": format!("{issuer}/token"),
            "jwks_uri": format!("{issuer}/jwks.json"),
            "token_endpoint_auth_methods_supported": ["client_secret_basic"],
        })))
        .mount(&as_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/jwks.json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"keys": [{
            "kty": "RSA", "use": "sig", "kid": KID, "alg": "RS256",
            "n": RSA_KEY.1, "e": RSA_KEY.2,
        }]})))
        .mount(&as_server)
        .await;

    let listener = turul_rt::net::TcpListener::bind(([127, 0, 0, 1], 0).into())
        .await
        .unwrap();
    let resource = format!(
        "http://127.0.0.1:{}/mcp",
        listener.local_addr().unwrap().port()
    );
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(Issuer {
            issuer: issuer.clone(),
            resource: resource.clone(),
        })
        .mount(&as_server)
        .await;

    let metadata = ProtectedResourceMetadata::new(&resource, vec![issuer.clone()])
        .unwrap()
        .with_scopes(vec!["mcp:read".into()]);
    let validator = Arc::new(
        hardened_validator(&format!("{issuer}/jwks.json"), &resource)
            .unwrap()
            .with_issuer(&issuer),
    );
    let middleware = Arc::new(
        OAuthResourceMiddleware::new(validator, metadata.clone())
            .with_required_scopes(vec!["mcp:read".into()]),
    );
    let well_known = Arc::new(WellKnownOAuthHandler::new(&metadata));
    let mut builder = McpServer::builder()
        .name("oauth-cc-e2e")
        .version("1.0.0")
        .tool(Echo::default())
        .middleware(middleware);
    for p in metadata.well_known_paths() {
        builder = builder.route(&p, well_known.clone());
    }
    let server = builder.build().unwrap();
    let mut running = server.serve(listener).await.expect("serve");
    tokio::spawn(async move { running.failed().await });
    let probe = reqwest::Client::new();
    for _ in 0..50 {
        if probe.get(&resource).send().await.is_ok() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    let client = turul_mcp_client::McpClientBuilder::new()
        .with_url(&resource)
        .unwrap()
        .with_oauth_client_credentials(ClientCredentials::client_secret(&issuer, CLIENT_ID, SECRET))
        .build()
        .unwrap();
    client
        .connect()
        .await
        .expect("connect through the OAuth flow");
    let tools = client.list_tools().await.expect("list_tools");
    assert!(tools.iter().any(|t| t.name == "echo"), "{tools:?}");
    let token_calls = as_server
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .filter(|r| r.url.path() == "/token")
        .count();
    assert_eq!(token_calls, 1);
}
