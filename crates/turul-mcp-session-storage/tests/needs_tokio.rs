//! On a backend other than Tokio, these stores return an error rather than panic.

#[cfg(feature = "sqlite")]
#[turul_rt::test(runtime = turul_rt_native::Runtime)]
async fn sqlite_names_itself_and_tokio_on_the_native_backend() {
    let error = turul_mcp_session_storage::SqliteSessionStorage::new()
        .await
        .err()
        .expect("an error without Tokio")
        .to_string();
    assert!(error.contains("SqliteSessionStorage"), "{error}");
    assert!(error.contains("Tokio backend"), "{error}");
}

#[cfg(feature = "postgres")]
#[turul_rt::test(runtime = turul_rt_native::Runtime)]
async fn postgres_names_itself_and_tokio_on_the_native_backend() {
    let error = turul_mcp_session_storage::PostgresSessionStorage::new()
        .await
        .err()
        .expect("an error without Tokio")
        .to_string();
    assert!(error.contains("PostgresSessionStorage"), "{error}");
    assert!(error.contains("Tokio backend"), "{error}");
}

#[cfg(feature = "dynamodb")]
#[turul_rt::test(runtime = turul_rt_native::Runtime)]
async fn dynamodb_names_itself_and_tokio_on_the_native_backend() {
    let error = turul_mcp_session_storage::DynamoDbSessionStorage::new()
        .await
        .err()
        .expect("an error without Tokio")
        .to_string();
    assert!(error.contains("DynamoDbSessionStorage"), "{error}");
    assert!(error.contains("Tokio backend"), "{error}");
}
