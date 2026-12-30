//! JWT validation for OAuth 2.1 Resource Server.
//!
//! Signature verification, JWKS fetch/cache/refresh and the [`TokenClaims`]
//! shape are owned by [`turul_jwt_validator`]. This module re-exports that
//! surface and adds the framework's hardening policy on top.

use std::time::Duration;

pub use turul_jwt_validator::{
    JwksFetchErrorKind, JwksResponse, JwksTransport, JwtValidationError, JwtValidator, TokenClaims,
    TransportFuture,
};

/// The validator's own algorithm type, re-exported so callers can name
/// algorithms for [`JwtValidator::with_algorithms`] without depending on
/// `jsonwebtoken` themselves.
pub use turul_jwt_validator::Algorithm;

use crate::error::OAuthError;

/// Maximum age of a cached signing key before a `kid` hit is re-fetched anyway.
///
/// Bounds how long a key revoked at the authorization server stays usable.
pub const DEFAULT_MAX_AGE: Duration = Duration::from_secs(15 * 60);

/// How long keys may be served after a failed refresh, so a brief JWKS outage
/// degrades availability rather than rejecting every request.
///
/// Stale serving is a bounded overrun of [`DEFAULT_MAX_AGE`], so worst-case
/// revocation exposure is the sum of the two: 20 minutes.
pub const DEFAULT_STALE_WINDOW: Duration = Duration::from_secs(5 * 60);

/// Number of attempts for transient JWKS transport failures.
pub const DEFAULT_RETRY_ATTEMPTS: usize = 3;
/// Base delay for the retry backoff.
pub const DEFAULT_RETRY_BASE_DELAY: Duration = Duration::from_millis(100);

/// Builds a [`JwtValidator`] carrying this framework's hardening policy, fetching
/// keys with reqwest.
///
/// `turul-jwt-validator` ships `max_age`, the stale window and retry all
/// disabled, so a bare [`JwtValidator::new`] validates tokens against a key it
/// may cache for the lifetime of the process. This applies the framework
/// defaults and rejects a plaintext `jwks_uri`.
///
/// [`crate::oauth_resource_server`] calls this, so the convenience path and
/// hand-built multi-AS deployments share one definition of the policy.
///
/// # Errors
///
/// [`OAuthError::InvalidConfiguration`] if `jwks_uri` is not a valid URL, or
/// is neither `https` nor `http` on a loopback host. Also if this crate was
/// built with neither the `aws_lc_rs` nor the `rust_crypto` feature, or is called
/// on a backend other than Tokio.
#[cfg(feature = "jwks")]
pub fn hardened_validator(jwks_uri: &str, audience: &str) -> Result<JwtValidator, OAuthError> {
    check_policy(jwks_uri)?;
    // Built outside any runtime is fine; inside one that is not Tokio's, the first
    // key fetch would panic.
    if turul_rt_core::RuntimeHandle::try_current().is_some()
        && tokio::runtime::Handle::try_current().is_err()
    {
        return Err(OAuthError::InvalidConfiguration(
            "the jwks key fetch, built on reqwest, needs the Tokio backend (turul-rt-tokio); \
             on another backend use hardened_validator_with_transport"
                .to_string(),
        ));
    }
    Ok(harden(JwtValidator::new(jwks_uri, audience)))
}

/// [`hardened_validator`] with keys fetched through `transport`, such as
/// turul-jwt-validator's `TurulHttpTransport`, which needs no Tokio. The same
/// settings and URI rule apply.
///
/// # Errors
///
/// [`OAuthError::InvalidConfiguration`] as for [`hardened_validator`], apart from
/// the backend.
pub fn hardened_validator_with_transport(
    jwks_uri: &str,
    audience: &str,
    transport: impl JwksTransport,
) -> Result<JwtValidator, OAuthError> {
    check_policy(jwks_uri)?;
    Ok(harden(JwtValidator::new_with_transport(
        jwks_uri, audience, transport,
    )))
}

fn check_policy(jwks_uri: &str) -> Result<(), OAuthError> {
    if cfg!(not(any(feature = "aws_lc_rs", feature = "rust_crypto"))) {
        return Err(OAuthError::InvalidConfiguration(
            "no JWT crypto backend: enable the `aws_lc_rs` or `rust_crypto` feature of \
             turul-mcp-oauth"
                .to_string(),
        ));
    }
    require_secure_jwks_uri(jwks_uri)
}

fn harden(validator: JwtValidator) -> JwtValidator {
    validator
        .with_max_age(DEFAULT_MAX_AGE)
        .with_stale_window(DEFAULT_STALE_WINDOW)
        .with_retry(DEFAULT_RETRY_ATTEMPTS, DEFAULT_RETRY_BASE_DELAY)
}

/// Rejects a JWKS URI that would fetch signing keys over plaintext.
///
/// `http` on a loopback host is exempt so local development against a non-TLS
/// authorization server keeps working. No other scheme is.
fn require_secure_jwks_uri(jwks_uri: &str) -> Result<(), OAuthError> {
    let parsed = url::Url::parse(jwks_uri).map_err(|e| {
        OAuthError::InvalidConfiguration(format!("jwks_uri is not a valid URL: {}", e))
    })?;

    if parsed.scheme() == "https" {
        return Ok(());
    }

    // The exemption is for plaintext HTTP against a local authorization server,
    // not for any scheme that happens to name a loopback host — `ftp://localhost`
    // is not a JWKS endpoint and must not pass as one.
    if parsed.scheme() == "http" && is_loopback_host(parsed.host_str()) {
        return Ok(());
    }

    Err(OAuthError::InvalidConfiguration(format!(
        "jwks_uri must use https (http permitted on loopback only), got: {}",
        jwks_uri
    )))
}

fn is_loopback_host(host: Option<&str>) -> bool {
    matches!(host, Some("localhost" | "127.0.0.1" | "::1" | "[::1]"))
}

impl From<JwtValidationError> for OAuthError {
    fn from(err: JwtValidationError) -> Self {
        match err {
            JwtValidationError::InvalidToken(msg) => OAuthError::InvalidToken(msg),
            JwtValidationError::TokenExpired => OAuthError::TokenExpired,
            JwtValidationError::InvalidAudience => OAuthError::InvalidAudience,
            JwtValidationError::InvalidIssuer => OAuthError::InvalidIssuer,
            JwtValidationError::UnsupportedAlgorithm(alg) => OAuthError::UnsupportedAlgorithm(alg),
            JwtValidationError::KeyNotFound(kid) => OAuthError::KeyNotFound(kid),
            JwtValidationError::DecodingError(msg) => OAuthError::DecodingError(msg),
            JwtValidationError::JwksFetchError { kind, message } => {
                OAuthError::JwksFetchError { kind, message }
            }
            // `JwtValidationError` is #[non_exhaustive]; a variant added upstream
            // must not silently become a success or a mis-mapped error.
            other => OAuthError::InvalidToken(other.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Without a backend the first token would panic, so setup must fail instead.
    #[cfg(not(any(feature = "aws_lc_rs", feature = "rust_crypto")))]
    #[test]
    fn no_backend_is_refused_at_setup() {
        match hardened_validator("https://auth.example.com/jwks.json", "aud") {
            Err(OAuthError::InvalidConfiguration(m)) => {
                assert!(m.contains("aws_lc_rs"), "unexpected message: {m}")
            }
            Err(other) => panic!("expected InvalidConfiguration, got: {other}"),
            Ok(_) => panic!("a build with no crypto backend must be refused"),
        }
    }

    #[test]
    fn https_jwks_uri_accepted() {
        assert!(hardened_validator("https://auth.example.com/jwks.json", "aud").is_ok());
    }

    #[test]
    fn plaintext_jwks_uri_rejected() {
        // `JwtValidator` is not Debug, so unwrap_err() is unavailable here.
        match hardened_validator("http://auth.example.com/jwks.json", "aud") {
            Err(OAuthError::InvalidConfiguration(m)) => {
                assert!(m.contains("must use https"), "unexpected message: {m}")
            }
            Err(other) => panic!("expected InvalidConfiguration, got: {other}"),
            Ok(_) => panic!("plaintext jwks_uri must be rejected"),
        }
    }

    #[test]
    fn loopback_plaintext_jwks_uri_accepted() {
        // The documented local-development shape must keep working.
        for uri in [
            "http://localhost:9000/.well-known/jwks.json",
            "http://127.0.0.1:9000/jwks.json",
        ] {
            assert!(
                hardened_validator(uri, "aud").is_ok(),
                "loopback must be exempt: {uri}"
            );
        }
    }

    #[test]
    fn non_http_scheme_on_loopback_rejected() {
        // The loopback exemption is scheme-scoped: a non-HTTP scheme naming a
        // loopback host is not a JWKS endpoint and must not slip through.
        for uri in [
            "ftp://localhost/jwks.json",
            "file://localhost/jwks.json",
            "ws://127.0.0.1/jwks.json",
        ] {
            match hardened_validator(uri, "aud") {
                Err(OAuthError::InvalidConfiguration(_)) => {}
                Err(other) => panic!("expected InvalidConfiguration for {uri}, got: {other}"),
                Ok(_) => panic!("non-http loopback scheme must be rejected: {uri}"),
            }
        }
    }

    #[test]
    fn malformed_jwks_uri_rejected() {
        assert!(matches!(
            hardened_validator("not a url", "aud"),
            Err(OAuthError::InvalidConfiguration(_))
        ));
    }

    #[test]
    fn jwks_fetch_error_preserves_kind() {
        let converted: OAuthError = JwtValidationError::JwksFetchError {
            kind: JwksFetchErrorKind::Timeout,
            message: "timed out".to_string(),
        }
        .into();
        assert!(
            matches!(
                converted,
                OAuthError::JwksFetchError {
                    kind: JwksFetchErrorKind::Timeout,
                    ..
                }
            ),
            "the typed fetch-failure discriminant must survive conversion, got: {converted}"
        );
    }

    #[test]
    fn expiry_and_audience_map_to_their_own_variants() {
        assert!(matches!(
            OAuthError::from(JwtValidationError::TokenExpired),
            OAuthError::TokenExpired
        ));
        assert!(matches!(
            OAuthError::from(JwtValidationError::InvalidAudience),
            OAuthError::InvalidAudience
        ));
    }
}
