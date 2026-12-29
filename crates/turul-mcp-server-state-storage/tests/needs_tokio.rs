//! On a backend other than Tokio, these stores return an error rather than panic.

#[cfg(feature = "sqlite")]
#[turul_rt::test(runtime = turul_rt_native::Runtime)]
async fn sqlite_names_itself_and_tokio_on_the_native_backend() {
    let error = turul_mcp_server_state_storage::SqliteServerStateStorage::new(
        turul_mcp_server_state_storage::SqliteServerStateConfig::default(),
    )
    .await
    .err()
    .expect("an error without Tokio")
    .to_string();
    assert!(error.contains("SqliteServerStateStorage"), "{error}");
    assert!(error.contains("Tokio backend"), "{error}");
}

#[cfg(feature = "postgres")]
#[turul_rt::test(runtime = turul_rt_native::Runtime)]
async fn postgres_names_itself_and_tokio_on_the_native_backend() {
    let error = turul_mcp_server_state_storage::PostgresServerStateStorage::new()
        .await
        .err()
        .expect("an error without Tokio")
        .to_string();
    assert!(error.contains("PostgresServerStateStorage"), "{error}");
    assert!(error.contains("Tokio backend"), "{error}");
}

#[cfg(feature = "dynamodb")]
#[turul_rt::test(runtime = turul_rt_native::Runtime)]
async fn dynamodb_names_itself_and_tokio_on_the_native_backend() {
    let error = turul_mcp_server_state_storage::DynamoDbServerStateStorage::new()
        .await
        .err()
        .expect("an error without Tokio")
        .to_string();
    assert!(error.contains("DynamoDbServerStateStorage"), "{error}");
    assert!(error.contains("Tokio backend"), "{error}");
}
