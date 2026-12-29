//! On a backend other than Tokio, building the Lambda server returns an error rather
//! than panic later.

use turul_mcp_aws_lambda::LambdaMcpServerBuilder;

#[turul_rt::test(runtime = turul_rt_native::Runtime)]
async fn building_names_lambda_and_tokio() {
    let error = LambdaMcpServerBuilder::new()
        .build()
        .await
        .err()
        .expect("an error without Tokio")
        .to_string();
    assert!(error.contains("Lambda"), "{error}");
    assert!(error.contains("Tokio backend"), "{error}");
}
