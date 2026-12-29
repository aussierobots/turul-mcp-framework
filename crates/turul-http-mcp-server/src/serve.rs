//! The 2026-07-28 server as a [`turul_http::Handler`].

use std::sync::Arc;

use http_body_util::BodyExt;
use turul_http::{Body, BodyError, Handler, Request, RequestContext, Response, StatusCode};
use turul_rt_core::BoxFuture;

use crate::routes::{RouteRegistry, route_body};
use crate::server::ServerConfig;
use crate::{CorsLayer, StreamableHttpHandler};

/// Answers every request of an MCP server: the MCP endpoint, custom routes, and 404 for the
/// rest. Any `turul-http` server can host it.
#[derive(Clone)]
pub struct McpHandler(Arc<Parts>);

struct Parts {
    config: ServerConfig,
    streamable: StreamableHttpHandler,
    routes: Arc<RouteRegistry>,
}

impl McpHandler {
    pub(crate) fn new(
        config: ServerConfig,
        streamable: StreamableHttpHandler,
        routes: Arc<RouteRegistry>,
    ) -> Self {
        Self(Arc::new(Parts {
            config,
            streamable,
            routes,
        }))
    }

    /// Returns the registry of open streams, for the framework's own tests.
    #[doc(hidden)]
    #[doc(hidden)]
    pub fn stream_manager(&self) -> Arc<crate::StreamManager> {
        self.0.streamable.stream_manager()
    }
}

impl Handler for McpHandler {
    fn handle(
        &self,
        request: Request<Body>,
        _cx: RequestContext,
    ) -> BoxFuture<'static, Response<Body>> {
        let parts = Arc::clone(&self.0);
        Box::pin(async move { parts.answer(request).await })
    }
}

impl Parts {
    async fn answer(&self, request: Request<Body>) -> Response<Body> {
        let mut response = if self.streamable.stream_manager().lifecycle().is_stopped() {
            crate::lifecycle::refusal().map(Body::full)
        } else if request.uri().path() == self.config.mcp_path {
            self.streamable
                .handle_request(request)
                .await
                .map(|body| Body::wrap(body.map_err(|e| BodyError::Source(Box::new(e)))))
        } else {
            match self.routes.match_route(request.uri().path()) {
                Ok(Some(route)) => {
                    let route = Arc::clone(route);
                    route.handle(request).await
                }
                Ok(None) => {
                    let mut response = Response::new(route_body("Not Found"));
                    *response.status_mut() = StatusCode::NOT_FOUND;
                    response
                }
                Err(invalid) => {
                    tracing::warn!("refused the path {}: {invalid}", request.uri().path());
                    invalid.into_response()
                }
            }
        };
        // A custom route that sets its own CORS headers keeps them.
        if self.config.enable_cors
            && !response
                .headers()
                .contains_key("Access-Control-Allow-Origin")
        {
            CorsLayer::apply_cors_headers(response.headers_mut());
        }
        response
    }
}
