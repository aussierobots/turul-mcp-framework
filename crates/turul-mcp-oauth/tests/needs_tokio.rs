//! On a backend other than Tokio, the reqwest key fetch returns an error rather than
//! panic.

#![cfg(all(feature = "jwks", any(feature = "aws_lc_rs", feature = "rust_crypto")))]

#[turul_rt::test(runtime = turul_rt_native::Runtime)]
async fn the_reqwest_validator_names_itself_and_tokio() {
    let error = turul_mcp_oauth::hardened_validator("https://as.example/jwks.json", "aud")
        .err()
        .expect("an error without Tokio")
        .to_string();
    assert!(error.contains("jwks"), "{error}");
    assert!(error.contains("Tokio backend"), "{error}");
}

#[test]
fn the_validator_can_be_built_before_the_runtime_is() {
    turul_mcp_oauth::hardened_validator("https://as.example/jwks.json", "aud").unwrap();
}
